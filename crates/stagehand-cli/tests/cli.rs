#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
//! `stagehand` as a user or another project's script runs it. Memory levels are rehearsed through
//! `STAGEHAND_AVAILABLE_FILE` and the time of day through `STAGEHAND_CLOCK_FILE`, so these tests never depend on, or
//! press on, the machine's real memory or clock. The machine's memory stands in as 64 GiB, so the defaults made from
//! it are known: heavy runs start above 16 GiB, are stopped below 8 and killed below 5.3 (a quarter, an eighth and a
//! twelfth of 64, to a tenth). Its CPUs stand in only where nothing is pinned to them (`status`): a run is pinned to
//! real CPUs, so a test that runs one works its CPUs out from those the test itself may use.

use std::path::{Path, PathBuf};

#[path = "cli/clock_pilot.rs"]
mod clock_pilot;
#[path = "../../stagehand/tests/support/fake_game.rs"]
mod fake_game;
#[cfg(target_os = "linux")]
#[path = "cli/fresh_rounds.rs"]
mod fresh_rounds;
#[cfg(target_os = "linux")]
#[path = "cli/session_ready.rs"]
mod session_ready;
#[cfg(target_os = "linux")]
#[path = "cli/warm_reset.rs"]
mod warm_reset;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Lab {
    dir: tempfile::TempDir,
    /// Every stagehand a test started: whatever of them still runs when the test ends, passed or failed, is ended.
    spawned: std::cell::RefCell<Vec<u32>>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        #[cfg(unix)]
        for pid in self.spawned.borrow().iter() {
            // Asked to end, stagehand ends its run's whole tree; a stopped one is continued first.
            let _ = Command::new("kill").args(["-CONT", &pid.to_string()]).stderr(Stdio::null()).status();
            let _ = Command::new("kill").arg(pid.to_string()).stderr(Stdio::null()).status();
        }
    }
}

/// A configuration that answers quickly: memory read ten times a second, two seconds' grace.
const QUICK: &str = "[memory]\npoll_ms = 100\ngrace_s = 2\n";

impl Lab {
    fn new(config: &str, available: f64) -> Lab {
        let lab = Lab { dir: tempfile::tempdir().unwrap(), spawned: Default::default() };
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

    fn set_clock(&self, time: &str) {
        let tmp = self.path("clock.tmp");
        std::fs::write(&tmp, time).unwrap();
        std::fs::rename(tmp, self.path("clock")).unwrap();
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
            .env("STAGEHAND_CLOCK_FILE", self.path("clock"))
            .env("STAGEHAND_MACHINE_GIB", "64")
            .env_remove("STAGEHAND_MACHINE_CPUS")
            .env_remove("TZ")
            .current_dir(self.dir.path());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    /// `status` on a machine of `cpus` CPUs (0 to cpus-1).
    fn status_on(&self, cpus: usize) -> String {
        let out = self.cmd().env("STAGEHAND_MACHINE_CPUS", cpus.to_string()).arg("status").output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        text(&out.stdout)
    }

    fn spawn(&self, args: &[&str]) -> Child {
        let child = self.cmd().args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        self.spawned.borrow_mut().push(child.id());
        child
    }

    /// A project of its own (a repository) in the lab's folder, by the path it is known by (resolved: macOS's
    /// temporary folder is a link).
    fn project(&self, name: &str) -> PathBuf {
        let dir = self.path(name);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        dir.canonicalize().unwrap()
    }

    /// Wait until `status` lists the run `pid` in line, and give its line.
    fn in_line(&self, pid: u32) -> String {
        let needle = format!(": pid {pid} (");
        wait_for(
            || {
                let stdout = self.status_on(8);
                stdout.lines().find(|l| l.starts_with("line") && l.contains(&needle)).map(str::to_string)
            },
            Duration::from_secs(15),
        )
        .unwrap_or_else(|| panic!("pid {pid} never in line:\n{}", self.status_on(8)))
    }

    /// Start stagehand in `dir`, as that project's lab would.
    fn spawn_in(&self, dir: &Path, args: &[&str]) -> Child {
        let child =
            self.cmd().current_dir(dir).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        self.spawned.borrow_mut().push(child.id());
        child
    }

    fn run_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.cmd().current_dir(dir).args(args).output().unwrap()
    }

    /// Hold the one heavy slot from a project of its own until `release` is called with what this returns.
    fn hold_slot(&self) -> (Child, u32) {
        let holder = self.project("holder");
        let child =
            self.spawn_in(&holder, &["hold", "--", "sh", "-c", "echo $$ > ../held; while :; do sleep 0.1; done"]);
        let pid = self.pid("held");
        (child, pid)
    }

    fn release((child, pid): (Child, u32)) {
        Command::new("kill").arg(pid.to_string()).status().unwrap();
        let _ = finish(child, Duration::from_secs(30));
    }

    /// Queue a heavy run in `dir` that writes `name` to the lab's `order` file once let in; it is in line on return.
    fn queue(&self, dir: &Path, name: &str) -> Child {
        self.queue_with(dir, name, &[])
    }

    fn queue_with(&self, dir: &Path, name: &str, flags: &[&str]) -> Child {
        let line = format!("echo {name} >> {}", self.path("order").display());
        let mut args = vec!["hold", "--wait-max", "90"];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["--", "sh", "-c", &line]);
        let child = self.spawn_in(dir, &args);
        self.in_line(child.id());
        child
    }

    /// Queue a heavy run in `dir` that, let in, writes `name` to the lab's `order` file and holds its slot until
    /// `release`d.
    fn queue_holding(&self, dir: &Path, name: &str) -> (Child, String) {
        let line = format!(
            "echo {name} >> {}; echo $$ > {}; while :; do sleep 0.1; done",
            self.path("order").display(),
            self.path(&format!("{name}.pid")).display()
        );
        let child = self.spawn_in(dir, &["hold", "--wait-max", "90", "--", "sh", "-c", &line]);
        self.in_line(child.id());
        (child, format!("{name}.pid"))
    }

    fn order(&self) -> String {
        std::fs::read_to_string(self.path("order")).unwrap_or_default()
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

/// The CPUs this test may run on (and so the stagehand it starts), as the kernel lists them.
#[cfg(target_os = "linux")]
fn own_cpus() -> Vec<usize> {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let list = status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).unwrap().trim().to_string();
    list.split(',')
        .flat_map(|part| {
            let (a, b) = part.split_once('-').unwrap_or((part, part));
            a.parse::<usize>().unwrap()..=b.parse::<usize>().unwrap()
        })
        .collect()
}

/// The highest `share`th of `cpus` (never fewer than two where there are two), as the kernel lists CPUs: what the
/// README says a share is.
#[cfg(target_os = "linux")]
fn highest_share(cpus: &[usize], share: usize) -> String {
    let n = (cpus.len() / share).max(2.min(cpus.len()));
    let chosen = &cpus[cpus.len() - n..];
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &c in chosen {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 == c => *end = c,
            _ => runs.push((c, c)),
        }
    }
    runs.iter().map(|&(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect::<Vec<_>>().join(",")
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
    // The defaults: the highest quarter of the CPUs it may use (never fewer than two), niceness 19.
    let cores = highest_share(&own_cpus(), 4);
    assert!(stdout.contains(&format!("Cpus_allowed_list:\t{cores}")), "{stdout}");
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
        text(&out.stderr).contains("NOT RUN (memory: 10.0 GiB available, a heavy run starts above 16)"),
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
        text(&out.stderr).contains("STOPPED (memory: 4.0 GiB available, below 5.3: killed at once)"),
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
    let expected = format!("NOT RUN (every heavy slot is held (1 of 1): pid {} (sleep) of ", first.id());
    assert!(text(&out.stderr).contains(&expected), "{}", text(&out.stderr));
    let status = lab.run(&["status"]);
    assert!(
        text(&status.stdout).contains(&format!("heavy slot 0: held by pid {} (sleep) of ", first.id())),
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
    let stdout = lab.status_on(8);
    for line in [
        format!("config: {}", lab.path("machine.toml").display()),
        "machine: 64.0 GiB of memory, 8 CPUs this process may use (0-7)".into(),
        "memory: 10.0 GiB available; heavy runs start above 16, everything is stopped below 8 and killed below 5.3; per-run cap none".into(),
        "): would wait (memory: 10.0 GiB available, a heavy run starts above 16)".into(),
        "cpu: cores quarter (6-7), nice 19".into(),
        "heavy runs at a time: 1".into(),
        "heavy slot 0: free".into(),
    ] {
        assert!(stdout.contains(&line), "missing `{line}` in\n{stdout}");
    }
}

#[test]
fn the_defaults_are_made_from_the_machine_and_the_file_overrides_them() {
    // A small machine: a quarter, an eighth and a twelfth of 8 GiB are 2, 1 and 0.7; a quarter of 2 CPUs is under the
    // floor of two, so both.
    let lab = Lab::new("", 3.0);
    let out =
        lab.cmd().env("STAGEHAND_MACHINE_GIB", "8").env("STAGEHAND_MACHINE_CPUS", "2").arg("status").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    for line in [
        "machine: 8.0 GiB of memory, 2 CPUs this process may use (0-1)",
        "heavy runs start above 2, everything is stopped below 1 and killed below 0.7",
        "): could start",
        "cpu: cores quarter (0-1), nice 19",
    ] {
        assert!(stdout.contains(line), "missing `{line}` in\n{stdout}");
    }

    // Any of it may be set: CPUs as a share or a count (the highest of those there are), or as a list, of which only
    // the CPUs there are count.
    for (cores, shown) in [
        ("\"half\"", "half (4-7)"),
        ("3", "3 (5-7)"),
        ("9", "9 (0-7)"),
        ("\"2,5-6\"", "2,5-6 (2,5-6)"),
        ("\"6-9\"", "6-9 (6-7)"),
    ] {
        std::fs::write(lab.path("machine.toml"), format!("[memory]\nstart_above_gib = 20\n[cpu]\ncores = {cores}\n"))
            .unwrap();
        let stdout = lab.status_on(8);
        assert!(stdout.contains(&format!("cpu: cores {shown}, nice 19")), "{cores}: {stdout}");
        assert!(
            stdout.contains("heavy runs start above 20, everything is stopped below 8 and killed below 5.3"),
            "{stdout}"
        );
    }
    // None of the CPUs there are, or none at all: refused when the file is read.
    for cores in ["\"8-9\"", "0"] {
        std::fs::write(lab.path("machine.toml"), format!("[cpu]\ncores = {cores}\n")).unwrap();
        let out = lab.cmd().env("STAGEHAND_MACHINE_CPUS", "8").arg("status").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{cores}: {}", text(&out.stdout));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_window_of_the_schedule_holds_its_limits_while_it_lasts() {
    // By day one heavy run on the first CPU this test may use; from 01:00 to 09:00 two, on its first two, stopped only
    // below 4 GiB.
    let own = own_cpus();
    let day_cpu = own[0].to_string();
    let night_cores = own.iter().take(2).map(usize::to_string).collect::<Vec<_>>().join(",");
    let lab = Lab::new(
        &format!(
            "{QUICK}[cpu]\ncores = \"{day_cpu}\"\n[[schedule]]\nfrom = \"01:00\"\nto = \"09:00\"\nheavy_slots = 2\ncores = \"{night_cores}\"\nstop_below_gib = 4\nkill_below_gib = 3\n"
        ),
        20.0,
    );
    lab.set_clock("02:00");
    let stdout = lab.status_on(8);
    for line in [
        &format!("schedule 01:00-09:00: heavy slots 2, stop below 4, kill below 3, cores {night_cores}"),
        "now (02:00 rehearsed): in the window 01:00-09:00",
        "heavy runs start above 16, everything is stopped below 4 and killed below 3",
        &format!("cpu: cores {night_cores} ("),
        "heavy runs at a time: 2",
    ] {
        assert!(stdout.contains(line), "missing `{line}` in\n{stdout}");
    }
    let night_shown = highest_share(&own[..own.len().min(2)], 1);

    // Queued by day behind a run, a run is let in when the window opens, and holds to the window's CPUs.
    lab.set_clock("00:59");
    let day = lab.spawn(&["hold", "--", "sh", "-c", "echo $$ > day; while :; do sleep 0.1; done"]);
    let day_pid = lab.pid("day");
    let mut queued = lab.spawn(&["hold", "--wait-max", "30", "--", "grep", "Cpus_allowed_list", "/proc/self/status"]);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(queued.try_wait().unwrap().is_none(), "one run at a time by day");
    lab.set_clock("02:00");
    let (out, _) = finish(queued, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains(&format!("Cpus_allowed_list:\t{night_shown}")), "{}", text(&out.stdout));

    // A second night run, in the window's second slot.
    let night = lab.spawn(&["hold", "--", "sh", "-c", "echo $$ > night; while :; do sleep 0.1; done"]);
    let night_pid = lab.pid("night");

    // At 09:00 one run at a time again: with the day run gone, the night run still counts, so the next one waits.
    lab.set_clock("10:00");
    Command::new("kill").arg(day_pid.to_string()).status().unwrap();
    let (out, _) = finish(day, Duration::from_secs(30));
    assert_ne!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let out = lab.run(&["hold", "--no-wait", "--", "true"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(text(&out.stderr).contains("NOT RUN (every heavy slot is held (1 of 1): pid"), "{}", text(&out.stderr));
    let stdout = lab.status_on(8);
    for line in [
        "now (10:00 rehearsed): in no window, the machine's own limits",
        "heavy runs at a time: 1",
        "heavy slot 0: free",
        "(beyond the slots of this time; it counts until it ends)",
        "): would wait (every heavy slot is held (1 of 1): pid",
    ] {
        assert!(stdout.contains(line), "missing `{line}` in\n{stdout}");
    }

    // A running run's memory lines follow the clock: 4.5 GiB is above the night's stop line of 4, and under both of
    // the day's (8 and 5.3), where the night run is stopped gently, not killed.
    lab.set_clock("02:00");
    lab.set_available(4.5);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!gone(night_pid), "4.5 GiB is above the night's stop line of 4");
    lab.set_clock("10:00");
    let (out, _) = finish(night, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(75));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("STOPPED (memory: 4.5 GiB available, below 8)"), "{stderr}");
    assert!(!stderr.contains("killed at once"), "{stderr}");
    assert!(all_gone(&[night_pid]));
}

#[cfg(target_os = "linux")]
#[test]
fn a_run_being_stopped_is_killed_at_once_when_memory_falls_through_the_kill_line() {
    let lab = Lab::new("[memory]\npoll_ms = 100\ngrace_s = 30\n", 20.0);
    let child = lab.spawn(&[
        "hold",
        "--",
        "sh",
        "-c",
        "trap 'echo asked > asked' TERM; echo $$ > fg; while :; do sleep 0.1; done",
    ]);
    let fg = lab.pid("fg");
    lab.set_available(7.0);
    // Asked to end (below the stop line of 8), it ignores the request.
    wait_for(|| lab.path("asked").is_file().then_some(()), Duration::from_secs(10)).expect("asked to end");
    assert!(!gone(fg));
    lab.set_available(4.0);
    let (out, took) = finish(child, Duration::from_secs(25));
    assert_eq!(out.status.code(), Some(75));
    assert!(took < Duration::from_secs(10), "killed at once, not after the thirty seconds' grace: {took:?}");
    assert!(
        text(&out.stderr).contains("STOPPED (memory: 4.0 GiB available, below 5.3: killed at once)"),
        "{}",
        text(&out.stderr)
    );
    assert!(all_gone(&[fg]));
}

#[cfg(unix)]
#[test]
fn a_stagehand_stuck_mid_admission_holds_no_one_up_for_long() {
    let lab = Lab::quick(20.0);
    let gate = std::fs::File::create(lab.path("run").join("admission.lock")).unwrap();
    gate.lock().unwrap();
    let (out, took) = finish(lab.spawn(&["hold", "--no-wait", "--", "true"]), Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(75));
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert!(text(&out.stderr).contains("holds the admission lock"), "{}", text(&out.stderr));
    drop(gate);
    assert_eq!(lab.run(&["hold", "--no-wait", "--", "true"]).status.code(), Some(0));
}

#[cfg(unix)]
#[test]
fn a_run_that_says_what_it_needs_waits_for_room_above_the_stop_line() {
    // 64 GiB: heavy runs start above 16 and stop below 8. A run that needs 9 GiB starts above 17; one that needs 70
    // could never start, and says so at once rather than waiting for ever.
    let lab = Lab::quick(16.5);
    let out = lab.run(&["hold", "--no-wait", "--needs-gib", "9", "--", "true"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(
        text(&out.stderr).contains("this run needs 9.0 GiB above the stop line at 8, so it starts above 17.0"),
        "{}",
        text(&out.stderr)
    );
    lab.set_available(17.5);
    assert_eq!(lab.run(&["hold", "--no-wait", "--needs-gib", "9", "--", "true"]).status.code(), Some(0));
    let out = lab.run(&["hold", "--needs-gib", "70", "--", "true"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(text(&out.stderr).contains("more than this machine's 64.0 GiB of memory"), "{}", text(&out.stderr));
}

#[cfg(unix)]
#[test]
fn a_schedule_read_in_no_known_time_zone_does_not_apply() {
    // Windows over the whole day; with a machine time zone that cannot be read, the machine's own single slot holds,
    // whatever TZ the run has: a file that is not a zone, a link to nothing, a stand-in that is not there.
    let lab = Lab::new(
        "[[schedule]]\nfrom = \"00:00\"\nto = \"12:00\"\nheavy_slots = 2\n[[schedule]]\nfrom = \"12:00\"\nto = \"00:00\"\nheavy_slots = 2\n",
        20.0,
    );
    std::fs::write(lab.path("garbled"), "not a zone file").unwrap();
    std::os::unix::fs::symlink(lab.path("missing"), lab.path("dangling")).unwrap();
    for zone in ["garbled", "dangling", "absent"] {
        let out = lab
            .cmd()
            .env("STAGEHAND_ZONE_FILE", lab.path(zone))
            .env("TZ", "UTC")
            .env("STAGEHAND_MACHINE_CPUS", "8")
            .arg("status")
            .output()
            .unwrap();
        let stdout = text(&out.stdout);
        assert!(stdout.contains("now: the machine's time zone ("), "{zone}: {stdout}");
        assert!(stdout.contains("so no window applies: the machine's own limits"), "{zone}: {stdout}");
        assert!(stdout.contains("heavy runs at a time: 1"), "{zone}: {stdout}");
    }
}

/// A zone file (TZif, RFC 9636) of one fixed offset east of UTC in seconds, no daylight saving, named `abbr`: what a
/// zone database file holds, built here so the test needs none of the host's.
#[cfg(unix)]
fn fixed_zone(offset: i32, abbr: &str, posix: &str) -> Vec<u8> {
    // With no transitions, the version 1 block and the version 2 block are alike; the footer gives the rule after.
    let mut block = b"TZif2".to_vec();
    block.extend_from_slice(&[0; 15]);
    // isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt
    for count in [0u32, 0, 0, 0, 1, abbr.len() as u32 + 1] {
        block.extend_from_slice(&count.to_be_bytes());
    }
    block.extend_from_slice(&offset.to_be_bytes());
    block.extend_from_slice(&[0, 0]);
    block.extend_from_slice(abbr.as_bytes());
    block.push(0);
    let mut out = block.clone();
    out.extend_from_slice(&block);
    out.extend_from_slice(format!("\n{posix}\n").as_bytes());
    out
}

#[cfg(unix)]
#[test]
fn every_run_reads_the_schedule_in_the_machines_own_time_zone() {
    // The machine's zone here: seven hours behind UTC all year (Phoenix's), a file of the zone database linked to as
    // /etc/localtime links. Its local time now is worked out by hand from UTC; a window an hour either side of it
    // holds two slots, the rest of the day one.
    let lab = Lab::new(QUICK, 20.0);
    let zones = lab.path("zoneinfo/Lab");
    std::fs::create_dir_all(&zones).unwrap();
    std::fs::write(zones.join("Seven"), fixed_zone(-7 * 3600, "MST", "MST7")).unwrap();
    std::os::unix::fs::symlink("zoneinfo/Lab/Seven", lab.path("localtime")).unwrap();
    let utc = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let local = (utc - 7 * 3600).rem_euclid(86_400) / 60;
    let hhmm = |m: i64| format!("{:02}:{:02}", m.rem_euclid(1440) / 60, m.rem_euclid(1440) % 60);
    std::fs::write(
        lab.path("machine.toml"),
        format!(
            "{QUICK}[[schedule]]\nfrom = \"{}\"\nto = \"{}\"\nheavy_slots = 2\n",
            hhmm(local - 60),
            hhmm(local + 60)
        ),
    )
    .unwrap();
    let run = |c: &mut Command, tz: Option<&str>| {
        c.env("STAGEHAND_ZONE_FILE", lab.path("localtime"));
        if let Some(tz) = tz {
            c.env("TZ", tz);
        }
    };
    // Status, under no TZ and under zones far from the machine's, tells the machine's local time and its two slots.
    for tz in [None, Some("UTC"), Some("Pacific/Kiritimati"), Some(":/nonexistent")] {
        let mut c = lab.cmd();
        run(&mut c, tz);
        // (The machine's CPUs stand in for status only: a run is pinned to the CPUs the test itself may use.)
        let stdout = text(&c.env("STAGEHAND_MACHINE_CPUS", "8").arg("status").output().unwrap().stdout);
        let line = stdout.lines().find(|l| l.starts_with("now (")).unwrap_or_else(|| panic!("{tz:?}: {stdout}"));
        let shown = &line["now (".len()..];
        assert!(
            [local, local + 1].iter().any(|m| shown.starts_with(&format!("{} Lab/Seven): in the window ", hhmm(*m)))),
            "under TZ={tz:?}, expected {} Lab/Seven in the window: {line}",
            hhmm(local)
        );
        assert!(stdout.contains("heavy runs at a time: 2"), "{tz:?}: {stdout}");
    }
    // The stall this mends: with one slot held, a run started under TZ=UTC (seven hours on, past the window) still
    // takes the second slot at once.
    let held = lab.hold_slot();
    let mut c = lab.cmd();
    run(&mut c, Some("UTC"));
    let out = c.args(["hold", "--no-wait", "--", "true"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    Lab::release(held);
}

#[cfg(unix)]
#[test]
fn projects_take_turns_in_line_so_none_crowds_out_the_others() {
    let lab = Lab::quick(20.0);
    let (a, b) = (lab.project("a"), lab.project("b"));
    let held = lab.hold_slot();
    let a1 = lab.queue(&a, "a1");
    let a2 = lab.queue(&a, "a2");
    let b1 = lab.queue(&b, "b1");
    // Project a queued two runs before b queued one: one of a's, then b's, then a's other.
    for (n, (run, project)) in [(&a1, &a), (&b1, &b), (&a2, &a)].into_iter().enumerate() {
        let line = lab.in_line(run.id());
        assert!(line.starts_with(&format!("line {}: ", n + 1)), "{line}");
        assert!(line.contains(&format!(") of {}, waiting ", project.display())), "{line}");
    }
    Lab::release(held);
    for run in [a1, b1, a2] {
        let (out, _) = finish(run, Duration::from_secs(60));
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    assert_eq!(lab.order(), "a1\nb1\na2\n");
    assert!(lab.status_on(8).contains("line: no heavy run waiting"));
}

#[cfg(unix)]
#[test]
fn a_paused_project_keeps_its_place_but_lets_the_others_go_first() {
    let lab = Lab::quick(20.0);
    let (a, b) = (lab.project("a"), lab.project("b"));
    let held = lab.hold_slot();
    let mut a1 = lab.queue(&a, "a1");
    let out = lab.run_in(&a.join(".git"), &["pause"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains(&format!("paused {}", a.display())), "{}", text(&out.stdout));
    let (b1, b1_pid) = lab.queue_holding(&b, "b1");
    let b2 = lab.queue(&b, "b2");
    let stdout = lab.status_on(8);
    for line in [
        format!("line 1: pid {} (", b1.id()),
        format!("line (paused): pid {} (", a1.id()),
        format!("paused: {} for", a.display()),
    ] {
        assert!(stdout.contains(&line), "missing `{line}` in\n{stdout}");
    }
    // A paused project's new run waits too, and says why.
    let out = lab.run_in(&a, &["hold", "--no-wait", "--", "true"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(text(&out.stderr).contains(&format!("{} is paused", a.display())), "{}", text(&out.stderr));

    // With a paused, b1 goes first and holds the slot; a1 waits.
    Lab::release(held);
    let b1_pid = lab.pid(&b1_pid);
    assert!(a1.try_wait().unwrap().is_none(), "paused, a1 waits");
    // Resumed, a keeps the place it had: it began waiting before b2, and b was just served, so a1 goes before b2.
    let out = lab.run(&["resume", "--project", a.to_str().unwrap()]);
    assert!(text(&out.stdout).contains(&format!("resumed {}", a.display())), "{}", text(&out.stdout));
    assert!(lab.in_line(a1.id()).starts_with("line 1: "));
    Lab::release((b1, b1_pid));
    for run in [a1, b2] {
        let (out, _) = finish(run, Duration::from_secs(60));
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    assert_eq!(lab.order(), "b1\na1\nb2\n");
}

#[cfg(unix)]
#[test]
fn a_waiter_that_dies_leaves_the_line_by_itself() {
    let lab = Lab::quick(20.0);
    let (a, b) = (lab.project("a"), lab.project("b"));
    let held = lab.hold_slot();
    let mut a1 = lab.queue(&a, "a1");
    let b1 = lab.queue(&b, "b1");
    let a1_pid = a1.id();
    a1.kill().unwrap();
    let _ = a1.wait();
    let gone_from_line =
        wait_for(|| (!lab.status_on(8).contains(&format!(": pid {a1_pid} ("))).then_some(()), Duration::from_secs(10));
    assert!(gone_from_line.is_some(), "a dead waiter's ticket is cleared:\n{}", lab.status_on(8));
    Lab::release(held);
    let (out, took) = finish(b1, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert_eq!(lab.order(), "b1\n");
}

#[cfg(unix)]
#[test]
fn a_waiter_that_could_not_start_now_lets_the_next_one_go() {
    // a1 needs 30 GiB above the stop line of 8 (38 in all) with 20 available: it keeps its place, and b1 behind it,
    // which needs only the start line of 16, takes the slot.
    let lab = Lab::quick(20.0);
    let (a, b) = (lab.project("a"), lab.project("b"));
    let held = lab.hold_slot();
    let mut a1 = lab.queue_with(&a, "a1", &["--needs-gib", "30"]);
    let b1 = lab.queue(&b, "b1");
    Lab::release(held);
    let (out, _) = finish(b1, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let line = lab.in_line(a1.id());
    assert!(line.starts_with("line 1: ") && line.ends_with("(needs 38.0 GiB)"), "{line}");
    assert!(a1.try_wait().unwrap().is_none());
    lab.set_available(40.0);
    let (out, _) = finish(a1, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(lab.order(), "b1\na1\n");
}

#[cfg(unix)]
#[test]
fn a_stopped_waiter_keeps_its_place_but_holds_no_one_up() {
    /// A stopped process, continued and ended however the test ends.
    struct Stopped(u32);
    impl Drop for Stopped {
        fn drop(&mut self) {
            let _ = Command::new("kill").args(["-CONT", &self.0.to_string()]).status();
            // Ended too when the test fails, so nothing of it is left behind.
            if std::thread::panicking() {
                let _ = Command::new("kill").arg(self.0.to_string()).status();
            }
        }
    }
    let lab = Lab::quick(20.0);
    let (a, b) = (lab.project("a"), lab.project("b"));
    let held = lab.hold_slot();
    let a1 = lab.queue(&a, "a1");
    let b1 = lab.queue(&b, "b1");
    // Stopped (as Ctrl-Z stops it) between tries, never while it holds the admission lock (it holds that for
    // milliseconds of each half second), a1 tries no more: after a few seconds b1 goes past it.
    let gate = lab.path("run/admission.lock");
    let mut stopped = None;
    for _ in 0..40 {
        Command::new("kill").args(["-STOP", &a1.id().to_string()]).status().unwrap();
        let guard = Stopped(a1.id());
        std::thread::sleep(Duration::from_millis(50));
        let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&gate).unwrap();
        if file.try_lock().is_ok() {
            drop(file);
            stopped = Some(guard);
            break;
        }
        drop(guard);
        std::thread::sleep(Duration::from_millis(120));
    }
    let stopped = stopped.expect("a1 stopped outside admission");
    Lab::release(held);
    let (out, took) = finish(b1, Duration::from_secs(40));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(took < Duration::from_secs(30), "{took:?}");
    assert!(lab.in_line(a1.id()).ends_with("(not trying: stopped or hung?)"));
    // Continued, it takes its turn.
    drop(stopped);
    let (out, _) = finish(a1, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(lab.order(), "b1\na1\n");
}

#[test]
fn a_lock_file_of_another_tool_is_no_longer_named_in_the_machines_file() {
    // Other tools share the machine by running under `stagehand hold`: a file still naming one is refused, saying so.
    let lab = Lab::new("[locks]\nextra = [\"/some/heavy.lock\"]\n", 20.0);
    let out = lab.run(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("unknown field `extra`"), "{}", text(&out.stderr));
}

#[test]
fn status_gives_the_idle_time_as_it_is_set() {
    let lab = Lab::quick(20.0);
    assert!(lab.status_on(8).contains("a session with no request for 30 min gives up its slot"));
    std::fs::write(lab.path("machine.toml"), format!("{QUICK}[locks]\nidle_s = 20\n")).unwrap();
    assert!(lab.status_on(8).contains("a session with no request for 20 s gives up its slot"));
}

#[test]
fn a_bad_configuration_is_refused_with_its_reason() {
    // Above the machine's 16, where heavy runs start.
    let lab = Lab::new("[memory]\nstop_below_gib = 17\n", 20.0);
    let out = lab.run(&["hold", "--", "true"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("kill_below_gib <= stop_below_gib <= start_above_gib"), "{}", text(&out.stderr));

    // A window that would cross the thresholds, and windows that overlap, are refused the same way.
    std::fs::write(lab.path("machine.toml"), "[[schedule]]\nfrom = \"01:00\"\nto = \"09:00\"\nkill_below_gib = 9\n")
        .unwrap();
    let out = lab.run(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("schedule window 01:00-09:00"), "{}", text(&out.stderr));
    std::fs::write(
        lab.path("machine.toml"),
        "[[schedule]]\nfrom = \"22:00\"\nto = \"02:00\"\n[[schedule]]\nfrom = \"01:00\"\nto = \"09:00\"\n",
    )
    .unwrap();
    let out = lab.run(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("schedule windows 1 and 2 overlap at 01:00"), "{}", text(&out.stderr));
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
    let shown = dir.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
    let stdout = text(&out.stdout);
    for expected in [
        format!("game: {shown}"),
        format!("jar: {shown}/projectzomboid.jar"),
        format!("java: {shown}/jre64/bin/java{}", std::env::consts::EXE_SUFFIX),
    ] {
        assert!(stdout.lines().any(|line| line == expected), "{expected} in {stdout}");
    }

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
    let shown = dir.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
    let expected = format!("game: {shown}");
    assert!(text(&out.stdout).lines().any(|line| line == expected), "{}", text(&out.stdout));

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
    assert_eq!(out.status.code(), Some(75), "5 GiB is under the machine's 16");
    let out = lab.run(&["status", "--profile", "soak"]);
    let stdout = text(&out.stdout);
    assert!(stdout.contains("limits: profile soak"), "{stdout}");
    assert!(stdout.contains("heavy runs start above 6, everything is stopped below 3 and killed below 3"), "{stdout}");
    assert!(stdout.contains("profile soak: start above 6, stop below 3, kill below 3"), "{stdout}");
    assert!(stdout.contains("would wait (memory: 5.0 GiB available, a heavy run starts above 6)"), "{stdout}");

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
fn a_sender_who_cannot_admit_leaves_no_command_behind() {
    let lab = Lab::quick(20.0);
    let control = lab.path("ev/control");
    std::fs::create_dir_all(&control).unwrap();
    let gate = std::fs::File::create(control.join("admission.lock")).unwrap();
    gate.lock().unwrap();
    // A zero timeout makes this deterministic: admission gets one try and publishes no request.
    let child = lab.spawn(&["send", "--evidence", "ev", "--timeout", "0", "server", "ping"]);
    let (out, _) = finish(child, Duration::from_secs(15));
    assert_eq!(out.status.code(), Some(1));
    let error = text(&out.stderr);
    assert!(error.contains("the session's request admission is busy; the request was not sent"), "{error}");
    assert_eq!(std::fs::read_dir(&control).unwrap().count(), 1, "only the lock file remains");
    drop(gate);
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

#[cfg(target_os = "linux")]
fn try_fake_client(name: &str, script: &str, attempts: &str) -> (Lab, Output) {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let home = lab.path("home");
    let bin = lab.path("bin");
    fs::create_dir_all(home.join("Zomboid")).unwrap();
    fs::create_dir(&bin).unwrap();
    fs::write(home.join("Zomboid/options.ini"), "termsOfServiceVersion=synthetic-fixture-only\n").unwrap();
    symlink("/bin/sh", bin.join("sh")).unwrap();
    symlink("/bin/true", bin.join("xdotool")).unwrap();
    let executable = |path: &Path, script: &str| {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    // Supply a display number over Stagehand's own pipe without opening a display or running a real X server.
    executable(&bin.join("Xvfb"), "#!/bin/sh\nprintf '93\\n' > \"/proc/self/fd/$2\"\nexec /bin/sleep 60\n");
    let game = fake_game(&lab.path("game"));
    fs::write(lab.path("scenario.toml"), "name = 'early agent'\n[[step]]\nsend = 'client0 ping'\n").unwrap();

    executable(&game.join("jre64/bin/java"), script);
    let out = lab
        .cmd()
        .env("HOME", &home)
        .env("PATH", &bin)
        .args([
            "scenario",
            "scenario.toml",
            "--single-player",
            "--no-wait",
            "--attempts",
            attempts,
            "--client-heap",
            "1024",
            "--game",
        ])
        .arg(&game)
        .args(["--evidence", name])
        .output()
        .unwrap();
    (lab, out)
}

#[cfg(target_os = "linux")]
#[test]
fn a_client_log_preserves_both_jvm_streams_in_order() {
    let (lab, out) = try_fake_client(
        "interleaved",
        r#"#!/bin/sh
printf '%s\n' 'OUT: before'
printf '%s\n' 'ERR: EARLY!' >&2
printf '%s\n' 'OUT: after!'
printf '%s\n' 'ERR: later!' >&2
exit 86
"#,
        "1",
    );
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let log = std::fs::read_to_string(lab.path("interleaved.failed-1/client0.log")).unwrap();
    assert_eq!(log, "OUT: before\nERR: EARLY!\nOUT: after!\nERR: later!\n");
}

#[cfg(target_os = "linux")]
#[test]
fn a_client_agent_refusal_before_the_console_is_fatal_without_retry() {
    use std::fs;

    let refusal = "STAGEHAND agent refused zombie/Lua/LuaManager: synthetic incompatible engine";
    for (name, line, code, attempts) in [("refused", refusal, 1, 1), ("generic", "synthetic generic JVM exit", 75, 2)] {
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{line}'\nexit 86\n");
        let (lab, out) = try_fake_client(name, &script, "2");
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{stderr}");
        let report = report_of(&lab, name);
        let checks = report["checks"].as_array().unwrap();
        assert_eq!(checks.len(), attempts, "{report}");
        let path = if code == 1 {
            assert_eq!(checks[0]["status"], "FAILED");
            assert!(checks[0]["detail"].as_str().unwrap().contains(refusal), "{report}");
            assert!(!lab.path("refused.failed-1").exists());
            let ev = lab.path("refused");
            let data = fs::read_to_string(ev.join("events.jsonl")).unwrap();
            assert!(
                data.lines().any(|line| {
                    let event: serde_json::Value = serde_json::from_str(line).unwrap();
                    event["source"] == "client0" && event["kind"] == "fatal" && event["line"].as_str() == Some(refusal)
                }),
                "{data}"
            );
            ev
        } else {
            assert!(checks.iter().all(|c| c["status"] == "NOT RUN"), "{report}");
            assert!(lab.path("generic.failed-2/client0.log").is_file());
            lab.path("generic.failed-1")
        };
        assert!(!path.join("client0-cache/console.txt").exists());
        assert_eq!(fs::read_to_string(path.join("client0.log")).unwrap().trim(), line);
    }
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

#[test]
fn scenario_durations_are_checked_before_session_setup() {
    let lab = Lab::quick(20.0);
    // A valid input should get as far as the next prerequisite, without starting a game or writing evidence.
    let evidence = lab.path("reserved");
    std::fs::create_dir(&evidence).unwrap();
    std::fs::write(evidence.join("marker"), "keep me").unwrap();
    let cases = [
        ("-1.0", false),
        ("nan", false),
        ("+inf", false),
        ("-inf", false),
        ("1e40", false),
        ("1e19", false),
        ("0", true),
        ("-0.0", true),
        ("0.25", true),
        ("30", true),
    ];
    for field in ["wait_s", "timeout_s"] {
        let operation = if field == "timeout_s" { "send = 'server ping'\n" } else { "" };
        for (seconds, valid) in cases {
            // On Linux, 1e19 fits a Duration but not the signed seconds of a monotonic deadline.
            if seconds == "1e19" && !cfg!(target_os = "linux") {
                continue;
            }
            std::fs::write(
                lab.path("duration.toml"),
                format!("name = 'duration probe'\n[[step]]\nwait_s = 0\n[[step]]\n{operation}{field} = {seconds}\n"),
            )
            .unwrap();
            let out = lab
                .cmd()
                .args(["scenario", "duration.toml", "--game", "missing", "--evidence", "reserved"])
                .output()
                .unwrap();
            let stderr = text(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{field}={seconds}: {stderr}");
            let expected =
                if valid { "evidence folder already exists".into() } else { format!("step 2 {field} must be finite") };
            assert!(stderr.contains(&expected), "{field}={seconds}: {stderr}");
        }
    }
    assert_eq!(std::fs::read_to_string(evidence.join("marker")).unwrap(), "keep me");
}

#[cfg(target_os = "linux")]
#[test]
fn screenshots_require_a_private_display_and_a_bounded_window_before_game_discovery() {
    let lab = Lab::quick(20.0);
    for (args, expected) in [
        (&["--no-display"][..], "needs a client on a private X display"),
        (&["--clients", "0"][..], "needs a client on a private X display"),
        (&["--window", "65535x65535"][..], "fits the 64 MiB capture limit"),
    ] {
        let out = lab
            .cmd()
            .args(["session", "--screenshots", "--game", "missing", "--evidence", "ev"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains(expected), "{}", text(&out.stderr));
        assert!(!lab.path("ev").exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_display_is_required_only_for_clients() {
    let lab = Lab::quick(20.0);
    let game = fake_game(&lab.path("game"));
    let bin = lab.path("bin");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).unwrap();
    let refusal = |clients: &str| {
        let out = lab
            .cmd()
            .env("HOME", lab.dir.path())
            .env("PATH", &bin)
            .env_remove("DISPLAY")
            .args(["session", "--game"])
            .arg(&game)
            .args(["--evidence", "ev", "--clients", clients, "--no-wait"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        text(&out.stderr)
    };

    // This private home has no terms acceptance. With no clients, that is the first missing prerequisite.
    let error = refusal("0");
    assert!(error.contains("read ~/Zomboid/options.ini"), "{error}");
    let error = refusal("1");
    assert!(error.contains("Xvfb is needed"), "{error}");
    std::os::unix::fs::symlink("/bin/true", bin.join("Xvfb")).unwrap();
    let error = refusal("1");
    assert!(error.contains("xdotool is needed"), "{error}");
    assert!(!lab.path("ev").exists());
}

#[test]
fn every_scenario_must_address_clients_in_the_resolved_session_before_startup() {
    let lab = Lab::quick(20.0);
    std::fs::write(lab.path("world.toml"), "name='world'\n[[step]]\nsend='server ping'\n").unwrap();
    std::fs::write(lab.path("send.toml"), "name='actor'\n[[step]]\nsend='client ping'\n").unwrap();
    std::fs::write(lab.path("watch.toml"), "name='watch'\n[[step]]\nevent={kind='beat', source='client1'}\n").unwrap();
    for (command, clients, files, diagnostic) in [
        ("selftest", "0", &[][..], "there is no client0 (the session has 0)"),
        (
            "scenario",
            "0",
            &["world.toml", "send.toml"][..],
            r#"scenario "actor", step 1: there is no client0 (the session has 0)"#,
        ),
        ("scenario", "1", &["watch.toml"][..], r#"scenario "watch", step 1: there is no client1 (the session has 1)"#),
    ] {
        let out = lab
            .cmd()
            .args([command, "--clients", clients, "--game", "missing", "--evidence", "ev"])
            .args(files)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains(diagnostic), "{}", text(&out.stderr));
        assert!(!lab.path("ev").exists());
    }
}

#[test]
fn reply_assertions_cannot_silently_pass_on_steps_that_do_not_send() {
    let lab = Lab::quick(20.0);
    // Only the valid send should reach the occupied evidence folder.
    std::fs::create_dir(lab.path("reserved")).unwrap();
    for (step, expected) in [
        ("wait_s=0\nexpect='never sent'", "step 1: expect requires send"),
        ("event={ kind='beat' }\nfails=true", "step 1: fails requires send"),
        ("speed=1000\nexpect='never sent'", "step 1: expect requires send"),
        ("console='help'\nfails=true", "step 1: fails requires send"),
        ("send='server probe'\nfails=true\nexpect='unknown'", "evidence folder already exists"),
    ] {
        std::fs::write(lab.path("case.toml"), format!("name='check'\n[[step]]\n{step}\n")).unwrap();
        let out = lab.run(&["scenario", "case.toml", "--game", "missing", "--evidence", "reserved"]);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains(expected), "{step}: {}", text(&out.stderr));
    }
}

#[test]
fn an_event_filter_without_a_field_is_refused_before_session_setup() {
    let lab = Lab::quick(20.0);
    // Reaching this already occupied folder proves a valid scenario passed preflight, without starting any game.
    std::fs::create_dir(lab.path("reserved")).unwrap();
    let cases = [
        ("kind = 'beat', at_least = 50", "step 2: event.at_least requires a non-empty event.field"),
        ("kind = 'beat', contains = 'expected'", "step 2: event.contains requires a non-empty event.field"),
        ("kind = 'beat', field = '', contains = 'null'", "step 2: event.contains requires a non-empty event.field"),
        ("kind = 'beat', field = '  ', at_least = 50", "step 2: event.at_least requires a non-empty event.field"),
        ("kind = 'beat', source = 'client0'", "evidence folder already exists"),
        ("kind = 'beat', field = 'fps', at_least = 50", "evidence folder already exists"),
        ("kind = 'beat', field = 'state', contains = 'ready'", "evidence folder already exists"),
    ];
    for (event, expected) in cases {
        std::fs::write(
            lab.path("event.toml"),
            format!("name = 'event probe'\n[[step]]\nwait_s = 0\n[[step]]\nevent = {{{event}}}\n"),
        )
        .unwrap();
        let out =
            lab.cmd().args(["scenario", "event.toml", "--game", "missing", "--evidence", "reserved"]).output().unwrap();
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{event}: {stderr}");
        assert!(stderr.contains(expected), "{event}: {stderr}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_send_reply_can_be_checked_exactly_without_changing_substring_expectations() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let home = lab.path("home");
    fs::create_dir_all(home.join("Zomboid")).unwrap();
    fs::write(home.join("Zomboid/options.ini"), "termsOfServiceVersion=synthetic-fixture-only\n").unwrap();
    let game = fake_game(&lab.path("game"));
    let java = game.join("jre64/bin/java");
    // Rehearse only the disposable server's ready and command/ACK files, never Lua or a real game.
    fs::write(
        &java,
        r#"#!/bin/bash
set -eu
cache=
for arg; do
    case "$arg" in
        -cachedir=*) cache=${arg#-cachedir=} ;;
    esac
done
[[ -n "$cache" ]] || exit 90
log="$cache/server-console.txt"
cmd="$cache/Lua/stagehand-cmd.txt"
printf 'SERVER STARTED\n' > "$log"
last=
while :; do
    if IFS= read -r -t 0.02 control && [[ "$control" == quit ]]; then
        exit 0
    fi
    if [[ -f "$cmd" ]] && read -r seq verb < "$cmd" && [[ "$seq" != "$last" ]]; then
        [[ "$verb" == probe-reset-value ]] || exit 91
        last=$seq
        printf '[STAGEHAND] ACK %s ok %s 10\n' "$seq" "$verb" >> "$log"
    fi
done
"#,
    )
    .unwrap();
    fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        lab.path("expect.toml"),
        "name = 'reset value'\nkeep_going = true\n\
         [[step]]\nname = 'legacy accepts 10'\nsend = 'server probe-reset-value'\nexpect = '0'\n\
         [[step]]\nname = 'exact rejects 10'\nsend = 'server probe-reset-value'\nexpect_exact = '0'\n\
         [[step]]\nname = 'exact accepts 10'\nsend = 'server probe-reset-value'\nexpect_exact = '10'\n",
    )
    .unwrap();
    let child = lab
        .cmd()
        .env("HOME", &home)
        .args(["scenario", "expect.toml", "--clients", "0", "--no-wait", "--attempts", "1", "--server-heap", "512"])
        .arg("--game")
        .arg(&game)
        .args(["--evidence", "ev"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (out, _) = finish(child, Duration::from_secs(20));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));

    let report = report_of(&lab, "ev");
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 5, "{report}");
    assert_eq!(checks[2]["status"], "PASSED");
    assert_eq!(checks[3]["status"], "FAILED");
    assert_eq!(checks[4]["status"], "PASSED");
    assert!(checks[3]["detail"].as_str().unwrap().contains("expected exactly \"0\", got ok 10"), "{report}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_scenario_needs_an_exact_observation_of_the_same_command() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let home = lab.path("home");
    fs::create_dir_all(home.join("Zomboid")).unwrap();
    fs::write(home.join("Zomboid/options.ini"), "termsOfServiceVersion=synthetic-fixture-only\n").unwrap();
    let game = fake_game(&lab.path("game"));
    let java = game.join("jre64/bin/java");
    // This is the protocol around a disposable server, not a substitute for game/fixture verification.
    fs::write(
        &java,
        r#"#!/bin/bash
set -eu
cache=
for arg; do case "$arg" in -cachedir=*) cache=${arg#-cachedir=};; esac; done
[[ -n "$cache" ]] || exit 90
log="$cache/server-console.txt"
cmd="$cache/Lua/stagehand-cmd.txt"
printf 'SERVER STARTED\n' > "$log"
last=
while :; do
    if IFS= read -r -t 0.02 control && [[ "$control" == quit ]]; then exit 0; fi
    if [[ -f "$cmd" ]] && read -r seq verb < "$cmd" && [[ "$seq" != "$last" ]]; then
        last=$seq
        case "$verb" in
          wrong-sequence) printf '[STAGEHAND] OBS %s 3 0.5 probe count=9007199254740993\n' "$((seq-1))" >> "$log" ;;
          wrong-value) printf '[STAGEHAND] OBS %s 4 0.5 probe count=9007199254740992\n' "$seq" >> "$log" ;;
          generic-event) printf '[STAGEHAND] EV probe seq=%s count=9007199254740993\n' "$seq" >> "$log" ;;
          exact-observation) printf '[STAGEHAND] OBS %s 6 0.5 probe count=9007199254740993\tLab Friend\302\240\n' "$seq" >> "$log" ;;
          *) exit 91 ;;
        esac
        printf '[STAGEHAND] ACK %s ok %s done\n' "$seq" "$verb" >> "$log"
    fi
done
"#,
    )
    .unwrap();
    fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
    let cases = ["wrong-sequence", "wrong-value", "generic-event", "exact-observation"];
    let mut scenario = String::from("name='correlated receipts'\nkeep_going=true\n");
    for verb in cases {
        scenario.push_str(&format!(
            "[[step]]\nsend='server {verb}'\nexpect_exact='done'\ntimeout_s=0.7\n\
             then_event={{kind='probe', field='count', equals=9007199254740993}}\n"
        ));
    }
    fs::write(lab.path("observation.toml"), scenario).unwrap();
    let child = lab
        .cmd()
        .env("HOME", &home)
        .args([
            "scenario",
            "observation.toml",
            "--clients",
            "0",
            "--no-wait",
            "--attempts",
            "1",
            "--server-heap",
            "512",
        ])
        .arg("--game")
        .arg(game)
        .args(["--evidence", "ev"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (out, _) = finish(child, Duration::from_secs(20));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(lab.path("ev/report.json").is_file(), "{}", text(&out.stderr));
    let report = report_of(&lab, "ev");
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 6, "{report}");
    for check in &checks[2..5] {
        assert_eq!(check["status"], "FAILED", "{report}");
        assert!(check["detail"].as_str().unwrap().contains("no correlated"), "{report}");
    }
    assert_eq!(checks[5]["status"], "PASSED", "{report}");
    assert!(checks[5]["detail"].as_str().unwrap().contains("Lab Friend\u{a0}"), "{report}");
}

#[test]
fn valid_client_targets_and_literal_event_sources_reach_game_discovery() {
    let lab = Lab::quick(20.0);
    let named = concat!(
        "name='roster'\n[session]\nclients=[{role='user'}, {role='user'}]\n",
        "[[step]]\nsend='client1 ping'\n",
        "[[step]]\nevent={kind='beat', source='client1'}\n",
    );
    let server = concat!(
        "name='world'\n[[step]]\nsend='server ping'\n",
        "[[step]]\nevent={kind='message', source='client01'}\n",
        "[[step]]\nevent={kind='message', source='client'}\n",
        "[[step]]\nevent={kind='message', field='side', contains='client1'}\n",
    );
    for (name, definition, args) in [("roster", named, &[][..]), ("server", server, &["--clients", "0"][..])] {
        std::fs::write(lab.path("scenario.toml"), definition).unwrap();
        let out = lab
            .cmd()
            .args(["scenario", "scenario.toml", "--game", "missing", "--attempts", "1", "--evidence", name])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains("no Project Zomboid"), "{}", text(&out.stderr));
    }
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

#[test]
fn a_failed_scenario_cannot_move_or_overwrite_another_runs_evidence() {
    let lab = Lab::quick(20.0);
    std::fs::write(lab.path("world.toml"), "name='world'\n").unwrap();
    let reports = [("report.json", b"first report\0".as_slice()), ("report.md", b"first summary\n".as_slice())];
    for (verb, files) in [("scenario", &["world.toml"][..]), ("selftest", &[][..])] {
        let ev = lab.path(verb);
        std::fs::create_dir(&ev).unwrap();
        for (name, bytes) in reports {
            std::fs::write(ev.join(name), bytes).unwrap();
        }
        let backup = lab.path(&format!("{verb}.failed-1"));
        for occupied in [false, true] {
            if occupied {
                std::fs::create_dir(&backup).unwrap();
                std::fs::write(backup.join("previous"), b"earlier attempt").unwrap();
            }
            let out = lab.cmd().args([verb, "--game", "missing", "--evidence", verb]).args(files).output().unwrap();
            assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
            assert!(text(&out.stderr).contains("evidence folder already exists"), "{}", text(&out.stderr));
            for (name, bytes) in reports {
                assert_eq!(std::fs::read(ev.join(name)).unwrap(), bytes);
            }
            assert_eq!(backup.exists(), occupied);
            if occupied {
                assert_eq!(std::fs::read(backup.join("previous")).unwrap(), b"earlier attempt");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn an_evidence_symlink_is_preserved_even_when_its_target_does_not_exist() {
    let lab = Lab::quick(20.0);
    std::fs::write(lab.path("world.toml"), "name='world'\n").unwrap();
    let target = lab.path("target");
    let link = lab.path("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    for exists in [false, true] {
        if exists {
            std::fs::create_dir(&target).unwrap();
            std::fs::write(target.join("report.json"), b"untouched").unwrap();
        }
        let out = lab.run(&["scenario", "world.toml", "--evidence", "link", "--game", "missing"]);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains("evidence folder already exists"), "{}", text(&out.stderr));
        assert_eq!(std::fs::read_link(&link).unwrap(), target);
        assert_eq!(target.exists(), exists);
        if exists {
            assert_eq!(std::fs::read(target.join("report.json")).unwrap(), b"untouched");
        }
        assert!(!lab.path("link.failed-1").exists());
    }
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

/// A small world for the simulation's tests, in upstream Kahlua2's environment (no game needed). What each scenario
/// does in a round is written out in `rules`, so every expected tally below is worked out from it by hand: `flaky`
/// loses every round whose number leaves 2 when divided by 3 (2, 5, 8, 11, ...).
const WORLD: &str = r#"
local World = {}
World.scenarios = { "steady", "flaky", { name = "drawn", draws = 3 } }
local rules = {
    steady = function(round) return true end,
    flaky = function(round) return round % 3 ~= 2 end,
    drawn = function(round) return true end,
}
function World.play(scenario, round, settings)
    local name = type(scenario) == "table" and scenario.name or scenario
    local draws = {}
    for i = 1, 3 do draws[i] = ZombRand(1000) end
    if settings.broken == name then error("no zombie here") end
    if settings.spin == name then while true do end end
    return { passed = rules[name](round), fingerprint = table.concat(draws, "-"), metrics = { kills = 2 } }
end
return World
"#;

#[path = "cli/tune.rs"]
mod tune;

fn sim_project(lab: &Lab, module: &str, environment: &str) -> PathBuf {
    let root = lab.path("proj");
    std::fs::create_dir_all(root.join("sim")).unwrap();
    std::fs::create_dir_all(root.join("mod")).unwrap();
    std::fs::write(
        root.join("stagehand.toml"),
        format!(
            "[mod]\nsource = \"mod\"\n\n[sim]\nmodule = \"World\"\nroots = [\"sim\"]\nenvironment = \"{environment}\"\nrounds = 6\n"
        ),
    )
    .unwrap();
    std::fs::write(root.join("sim/World.lua"), module).unwrap();
    root
}

fn sim(lab: &Lab, root: &Path, evidence: &str, args: &[&str]) -> Output {
    lab.cmd().arg("sim").arg("--root").arg(root).arg("--evidence").arg(lab.path(evidence)).args(args).output().unwrap()
}

fn report_of(lab: &Lab, evidence: &str) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(lab.path(evidence).join("report.json")).unwrap()).unwrap()
}

fn sim_json(lab: &Lab, evidence: &str) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(lab.path(evidence).join("sim.json")).unwrap()).unwrap()
}

/// The fingerprint `sim.json` holds for a scenario's round.
fn fingerprint(record: &serde_json::Value, scenario: &str, round: u64) -> String {
    record["rounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["scenario"] == scenario && r["round"] == round)
        .and_then(|r| r["fingerprint"].as_str())
        .unwrap_or_else(|| panic!("no fingerprint for {scenario} round {round}"))
        .to_string()
}

#[test]
fn a_simulation_is_held_to_its_record_and_records_anew() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    // No record yet: every round must pass, and flaky loses rounds 2 and 5 of 0 to 5.
    let out = sim(&lab, &root, "e1", &[]);
    assert_eq!(out.status.code(), Some(1), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(
        text(&out.stderr).contains("FAILED   flaky 4/6 passed, recorded 6; lost round 2, 5"),
        "{}",
        text(&out.stderr)
    );
    assert!(text(&out.stdout).contains("sim: 16/18 rounds passed in 3 scenarios (held to the record)"));
    assert!(text(&out.stdout).contains("sim: metrics summed over the rounds: kills=36"), "{}", text(&out.stdout));
    assert_eq!(report_of(&lab, "e1")["checks"][0]["name"], "workers");
    assert!(lab.path("e1/report.md").exists() && lab.path("e1/sim.log").exists());

    // Recording keeps what was measured, and the run is held to it.
    let out = sim(&lab, &root, "e2", &["--record"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("steady: 6; flaky: 4; drawn: 6"), "{}", text(&out.stdout));
    let baseline = std::fs::read_to_string(root.join("sim-baseline.toml")).unwrap();
    assert!(baseline.contains("rounds = 6") && baseline.contains("flaky = 4"), "{baseline}");
    assert_eq!(sim(&lab, &root, "e3", &[]).status.code(), Some(0));

    // Doing better passes and says so; doing worse than the record fails.
    std::fs::write(root.join("sim/World.lua"), WORLD.replace("return round % 3 ~= 2", "return round ~= 5")).unwrap();
    let out = sim(&lab, &root, "e4", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("sim: above the record: flaky (5, recorded 4)"), "{}", text(&out.stdout));
    std::fs::write(
        root.join("sim/World.lua"),
        WORLD.replace("steady = function(round) return true", "steady = function(round) return round ~= 1"),
    )
    .unwrap();
    let out = sim(&lab, &root, "e5", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("FAILED   steady 5/6 passed, recorded 6; lost round 1"),
        "{}",
        text(&out.stderr)
    );
    assert!(text(&out.stdout).contains("sim: below the record: steady (5, recorded 6)"), "{}", text(&out.stdout));
}

#[test]
fn off_the_record_every_round_must_pass() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    // Rounds 0 and 1: flaky loses neither.
    let out = sim(&lab, &root, "e1", &["--rounds", "2"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("6/6 rounds passed in 3 scenarios (every round must pass)"),
        "{}",
        text(&out.stdout)
    );
    // Round 2 alone: flaky loses it.
    let out = sim(&lab, &root, "e2", &["--first", "2", "--rounds", "1", "--only", "fla"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("FAILED   flaky 0/1 passed; lost round 2"), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("in 1 scenario (every"),
        "only the scenarios --only names: {}",
        text(&out.stdout)
    );
}

#[test]
fn the_hunt_keeps_the_rounds_it_finds_lost_and_every_plain_run_plays_them() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    assert_eq!(sim(&lab, &root, "e1", &["--record"]).status.code(), Some(0));
    // Rounds 6 to 11 past the record's six: flaky loses 8 and 11.
    let out = sim(&lab, &root, "e2", &["--hunt", "6", "--record"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("sim: hunt: 2 of 18 new rounds lost (from round 6)"), "{}", text(&out.stdout));
    let baseline = std::fs::read_to_string(root.join("sim-baseline.toml")).unwrap();
    assert_eq!(baseline.matches("[[hunted]]").count(), 2, "{baseline}");
    assert!(baseline.contains("round = 8") && baseline.contains("round = 11"), "{baseline}");

    // A plain run plays them, open targets that do not fail it.
    let out = sim(&lab, &root, "e3", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let hunted = report_of(&lab, "e3")["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "hunted rounds")
        .cloned()
        .unwrap();
    assert_eq!(hunted["detail"], "0/2 passed");
    fingerprint(&sim_json(&lab, "e3"), "flaky", 8);

    // Once one passes and is recorded as passed, losing it again fails a plain run.
    let better = WORLD.replace("return round % 3 ~= 2", "return round == 8 or round % 3 ~= 2");
    std::fs::write(root.join("sim/World.lua"), &better).unwrap();
    let out = sim(&lab, &root, "e4", &[]);
    assert_eq!(out.status.code(), Some(0));
    let checks = report_of(&lab, "e4")["checks"].clone();
    let hunted = checks.as_array().unwrap().iter().find(|c| c["name"] == "hunted rounds").unwrap();
    assert!(
        hunted["detail"].as_str().unwrap().contains("now passed (`stagehand sim --record` keeps it): flaky round 8")
    );
    assert_eq!(sim(&lab, &root, "e5", &["--record"]).status.code(), Some(0));
    std::fs::write(root.join("sim/World.lua"), WORLD).unwrap();
    let out = sim(&lab, &root, "e6", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("lost again, recorded as passed: flaky round 8"), "{}", text(&out.stderr));
}

#[test]
fn a_round_plays_the_same_on_any_worker_and_runs_compare_round_by_round() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    assert_eq!(sim(&lab, &root, "one", &["--only", "steady", "--workers", "1"]).status.code(), Some(0));
    let out = lab
        .cmd()
        .arg("sim")
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("three"))
        .args(["--only", "steady", "--workers", "3", "--compare"])
        .arg(lab.path("one"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let compare = report_of(&lab, "three")["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "compare")
        .cloned()
        .unwrap();
    assert_eq!(compare["status"], "PASSED");
    assert!(
        compare["detail"].as_str().unwrap().starts_with("6 rounds compared with a kahlua2 run (all the same)"),
        "{compare}"
    );

    // One round alone draws what it drew among the others.
    assert_eq!(
        sim(&lab, &root, "alone", &["--only", "steady", "--first", "4", "--rounds", "1"]).status.code(),
        Some(0)
    );
    assert_eq!(fingerprint(&sim_json(&lab, "alone"), "steady", 4), fingerprint(&sim_json(&lab, "one"), "steady", 4));

    // Another seed draws other numbers, and the comparison names where they first differ.
    let out = lab
        .cmd()
        .arg("sim")
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("seeded"))
        .args(["--only", "steady", "--seed", "9", "--compare"])
        .arg(lab.path("one"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("FAILED   compare 6 rounds compared with a kahlua2 run (1 scenario differs): steady (first at round 0: fingerprint"), "{}", text(&out.stderr));
}

#[test]
fn a_round_that_raises_fails_with_its_message_and_the_rest_play_on() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    let out = sim(&lab, &root, "e1", &["--set", "broken=drawn", "--only", "d"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("FAILED   drawn 0/6 passed; lost round 0, 1, 2, 3, 4, 5; round 0 raised: "), "{stderr}");
    assert!(stderr.contains("no zombie here"), "{stderr}");
    let out = sim(&lab, &root, "e2", &["--set", "broken=drawn"]);
    let report = report_of(&lab, "e2");
    let steady = report["checks"].as_array().unwrap().iter().find(|c| c["name"] == "steady").cloned().unwrap();
    assert_eq!(steady["status"], "PASSED", "the other scenarios played on: {}", text(&out.stderr));
}

#[test]
fn a_module_that_is_not_a_simulation_fails_the_workers_check_with_why() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, "return { scenarios = { 'a' } }", "kahlua2");
    let out = sim(&lab, &root, "e1", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains(
            "FAILED   workers worker 0 ended with error: stagehand sim: the simulation module must return a table"
        ),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_simulation_whose_play_keeps_state_between_rounds_fails_and_says_so() {
    let lab = Lab::quick(20.0);
    let module = "local n = 0\nreturn { scenarios = { 'a' }, play = function() n = n + 1 return { passed = true, fingerprint = n } end }";
    let root = sim_project(&lab, module, "kahlua2");
    let out = sim(&lab, &root, "e1", &["--workers", "1"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("a round 0 went another way when its worker played it again after 5 other rounds"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_module_with_no_scenarios_never_records_over_the_baseline() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    assert_eq!(sim(&lab, &root, "e1", &["--record"]).status.code(), Some(0));
    let before = std::fs::read_to_string(root.join("sim-baseline.toml")).unwrap();
    std::fs::write(root.join("sim/World.lua"), "return { scenarios = {}, play = function() return true end }").unwrap();
    let out = sim(&lab, &root, "e2", &["--record"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("the module lists no scenarios"), "{}", text(&out.stderr));
    assert_eq!(std::fs::read_to_string(root.join("sim-baseline.toml")).unwrap(), before);
}

#[test]
fn a_simulation_past_its_limits_is_stopped() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    // A worker past its instructions is that worker's failure, named.
    let out = sim(&lab, &root, "e1", &["--set", "spin=steady", "--only", "steady", "--instructions", "200000"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("ended with limit"), "{}", text(&out.stderr));
    // A run still going at its deadline is the guard's to stop: STOPPED, not the mod's failure.
    let started = Instant::now();
    let out = sim(&lab, &root, "e2", &["--set", "spin=steady", "--only", "steady", "--deadline", "2"]);
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report_of(&lab, "e2")["checks"][0]["status"], "STOPPED");
}

#[test]
fn a_simulation_waits_for_room_like_any_heavy_run() {
    let lab = Lab::quick(3.0);
    let root = sim_project(&lab, WORLD, "kahlua2");
    let out = sim(&lab, &root, "e1", &["--no-wait"]);
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    assert_eq!(report_of(&lab, "e1")["checks"][0]["status"], "NOT RUN");
}

#[test]
fn the_pz_environment_is_the_games_own_kahlua() {
    let lab = Lab::quick(20.0);
    // Only where the game is installed (CI has none).
    if !lab.cmd().arg("game").output().unwrap().status.success() {
        eprintln!("skipped: no installed game");
        return;
    }
    // The game's Kahlua makes the negation of 0 into 0, so 1 / -z is inf there and -inf in upstream Kahlua2.
    let module = "return { scenarios = { 'zero' }, play = function() local z = 0 return 1 / (-z) == math.huge end }";
    let root = sim_project(&lab, module, "pz");
    let out = sim(&lab, &root, "pz", &["--rounds", "1"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let record = sim_json(&lab, "pz");
    assert_eq!(record["environment"], "pz");
    let detail = record["environment_detail"].as_str().unwrap();
    assert!(
        detail.starts_with("pz: the game's Kahlua from") && detail.contains("stdlib.lua is the one checked"),
        "{detail}"
    );
    let root = sim_project(&lab, module, "kahlua2");
    assert_eq!(sim(&lab, &root, "k2", &["--rounds", "1"]).status.code(), Some(1));
}

/// A project with unit tests in upstream Kahlua2's environment: each file's verdict below follows from what the file
/// does, written out beside it.
fn unit_project(lab: &Lab, extra: &str) -> PathBuf {
    let root = lab.path("unitproj");
    for dir in ["mod/lua", "tests"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join("stagehand.toml"),
        format!(
            "[mod]\nsource = \"mod\"\n\n[unit]\ntests = [\"tests/test_*.lua\"]\nroots = [\"mod/lua\", \"mod/shadow\"]\nenvironment = \"kahlua2\"\nargs = [\"first\", \"second\"]\ntimeout_s = 2\n{extra}"
        ),
    )
    .unwrap();
    let files = [
        ("mod/lua/Calc.lua", "local Calc = {}\nfunction Calc.add(a, b) return a + b end\nreturn Calc\n"),
        (
            "mod/lua/Uses.lua",
            "local Store = require \"Store\"\nreturn { value = function() return Store.get() * 2 end }\n",
        ),
        ("tests/helper.lua", "return { check = function(c, m) if not c then error(m, 2) end end }\n"),
        // Passes: a module from the roots, a helper from the test's own folder, ARGS, and no global from another file.
        (
            "tests/test_calc.lua",
            "assert(Leaked == nil, 'a global leaked from another file')\nLeaked = true\nlocal Calc = require \"Calc\"\nlocal helper = require \"helper\"\nhelper.check(Calc.add(2, 3) == 5, '2 + 3')\nprint('args: ' .. table.concat(ARGS, ' '))\nprint('3 cases passed')\n",
        ),
        // Passes: a module stubbed in package.loaded before the code that needs it, package.preload, and Lua 5.1's
        // message for a module that is nowhere.
        (
            "tests/test_stub.lua",
            "assert(Leaked == nil, 'a global leaked from another file')\nLeaked = true\npackage.loaded['Calc'] = { add = function() return 'stub' end }\nassert(require('Calc').add() == 'stub', 'package.loaded comes before the roots')\npackage.preload['helper'] = function() return 'preloaded' end\nassert(require('helper') == 'preloaded', 'package.preload comes before the file beside the test')\npackage.loaded['Store'] = { get = function() return 21 end }\nassert(require('Uses').value() == 42)\npackage.preload['Gen'] = function(name) return { name = name } end\nassert(require('Gen').name == 'Gen' and require('Gen') == require('Gen'))\nlocal ok, e = pcall(require, 'Nope')\nassert(not ok and string.find(e, \"module 'Nope' not found\", 1, true), e)\nprint('not ok is only text here')\n",
        ),
        // Fails: an assertion that does not hold.
        ("tests/test_fails.lua", "local Calc = require \"Calc\"\nassert(Calc.add(2, 2) == 5, '2 + 2 is not 5')\n"),
        // Fails: it does not compile.
        ("tests/test_syntax.lua", "local x = = 1\n"),
        // Fails: it never ends, and is stopped after the project's 2 s.
        ("tests/test_spin.lua", "while true do end\n"),
        // Fails: a pcall catches the stop at its 2 s, and the file goes on to its end; past its time it is still
        // stopped.
        ("tests/test_swallow.lua", "pcall(function() while true do end end)\nprint('went on')\n"),
        // Passes: the first root shadows a later one; a package.path template, read from the project's root; a false
        // entry in package.loaded is loaded anew; clock() runs; a module that requires itself stops with Lua 5.1's
        // message.
        ("mod/shadow/Calc.lua", "return { add = function() return 'shadowed' end }\n"),
        ("fixtures/sample.lua", "return { from = 'fixtures' }\n"),
        ("mod/lua/Loop.lua", "return require 'Loop'\n"),
        (
            "tests/test_lua51.lua",
            "assert(require('Calc').add(1, 1) == 2, 'the first root shadows the second')\npackage.path = 'fixtures/?.lua;' .. package.path\nassert(require('sample').from == 'fixtures')\npackage.loaded['Gen'] = false\npackage.preload['Gen'] = function() return 'fresh' end\nassert(require('Gen') == 'fresh')\nlocal t = clock()\nassert(type(t) == 'number' and clock() >= t)\nlocal ok, e = pcall(require, 'Loop')\nassert(not ok and string.find(e, \"loop or previous error loading module 'Loop'\", 1, true), e)\nprint('lua 5.1 require')\n",
        ),
    ];
    std::fs::create_dir_all(root.join("mod/shadow")).unwrap();
    std::fs::create_dir_all(root.join("fixtures")).unwrap();
    for (path, text) in files {
        std::fs::write(root.join(path), text).unwrap();
    }
    root
}

fn unit(lab: &Lab, root: &Path, evidence: &str, args: &[&str]) -> Output {
    lab.cmd().arg("unit").arg("--root").arg(root).arg("--evidence").arg(lab.path(evidence)).args(args).output().unwrap()
}

#[test]
fn unit_runs_each_file_in_a_fresh_state_and_judges_it_by_how_it_ended() {
    let lab = Lab::quick(20.0);
    let root = unit_project(&lab, "");
    let started = Instant::now();
    let out = unit(&lab, &root, "e1", &["--workers", "1"]);
    assert_eq!(out.status.code(), Some(1), "{}{}", text(&out.stdout), text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("PASSED   tests/test_calc.lua 3 cases passed"), "{stderr}");
    assert!(stderr.contains("PASSED   tests/test_stub.lua not ok is only text here"), "{stderr}");
    assert!(stderr.contains("FAILED   tests/test_fails.lua raised: ") && stderr.contains("2 + 2 is not 5"), "{stderr}");
    assert!(stderr.contains("FAILED   tests/test_syntax.lua raised: "), "{stderr}");
    assert!(stderr.contains("FAILED   tests/test_spin.lua still running after 2 s"), "{stderr}");
    assert!(stderr.contains("FAILED   tests/test_swallow.lua still running after 2 s"), "{stderr}");
    assert!(stderr.contains("PASSED   tests/test_lua51.lua lua 5.1 require"), "{stderr}");
    assert!(text(&out.stdout).contains("unit: 3/7 files passed in kahlua2"), "{}", text(&out.stdout));
    assert!(started.elapsed() < Duration::from_secs(60));
    // Each file's own log holds what it printed, and the error with its traceback.
    let report = report_of(&lab, "e1");
    let calc = report["checks"].as_array().unwrap().iter().find(|c| c["name"] == "tests/test_calc.lua").unwrap();
    let calc_log = std::fs::read_to_string(calc["log"].as_str().unwrap()).unwrap();
    assert!(calc_log.contains("args: first second\n"), "{calc_log}");
    let fails = report["checks"].as_array().unwrap().iter().find(|c| c["name"] == "tests/test_fails.lua").unwrap();
    let fails_log = std::fs::read_to_string(fails["log"].as_str().unwrap()).unwrap();
    assert!(fails_log.contains("--- error: ") && fails_log.contains("2 + 2 is not 5"), "{fails_log}");
}

#[test]
fn unit_judges_output_by_the_projects_pass_and_fail_patterns() {
    let lab = Lab::quick(20.0);
    let root = unit_project(&lab, "pass = \"^\\\\d+ cases passed$\"\nfail = [\"^not ok\"]\n");
    let out = unit(&lab, &root, "e1", &["--only", "test_calc"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = unit(&lab, &root, "e2", &["--only", "test_stub"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("FAILED   tests/test_stub.lua fail pattern: not ok is only text here"),
        "{}",
        text(&out.stderr)
    );
    std::fs::write(root.join("tests/test_quiet.lua"), "print('nothing to count')\n").unwrap();
    let out = unit(&lab, &root, "e3", &["--only", "test_quiet"]);
    assert!(
        text(&out.stderr)
            .contains("FAILED   tests/test_quiet.lua no line matched the pass pattern `^\\d+ cases passed$`"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn unit_runs_the_files_named_and_says_when_none_match() {
    let lab = Lab::quick(20.0);
    let root = unit_project(&lab, "");
    let out = unit(
        &lab,
        &root,
        "e1",
        &[root.join("tests/test_calc.lua").to_str().unwrap(), root.join("tests/test_stub.lua").to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("unit: 2/2 files passed"), "{}", text(&out.stdout));
    let out = unit(&lab, &root, "e2", &["--only", "no-such-test"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("no test files to run"), "{}", text(&out.stderr));
}

#[test]
fn unit_in_the_pz_environment_is_the_games_own_kahlua() {
    let lab = Lab::quick(20.0);
    if !lab.cmd().arg("game").output().unwrap().status.success() {
        eprintln!("skipped: no installed game");
        return;
    }
    let root = unit_project(&lab, "");
    // The game's Kahlua makes the negation of 0 into 0, so 1 / -z is inf there and -inf in upstream Kahlua2; and a
    // module of the game's own (media/lua/shared/luautils.lua, which defines luautils.stringStarts) is found after the
    // project's roots.
    std::fs::write(
        root.join("tests/test_pz.lua"),
        "local z = 0\nassert(1 / (-z) == math.huge, 'not the game Kahlua')\nrequire 'luautils'\nassert(luautils.stringStarts('stagehand', 'stage'))\nprint('pz')\n",
    )
    .unwrap();
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap().replace("kahlua2", "pz");
    std::fs::write(root.join("stagehand.toml"), toml).unwrap();
    let out = unit(&lab, &root, "pz", &["--only", "test_pz"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap().replace("\"pz\"", "\"kahlua2\"");
    std::fs::write(root.join("stagehand.toml"), toml).unwrap();
    assert_eq!(unit(&lab, &root, "k2", &["--only", "test_pz"]).status.code(), Some(1));
}

#[test]
fn unit_stops_files_and_runs_at_their_limits_and_says_so() {
    let lab = Lab::quick(20.0);
    let root = unit_project(&lab, "");
    // --timeout over the project's own, --instructions and --arg.
    let out = unit(&lab, &root, "t", &["--only", "tests/test_spin", "--timeout", "1"]);
    assert!(
        text(&out.stderr).contains("FAILED   tests/test_spin.lua still running after 1 s"),
        "{}",
        text(&out.stderr)
    );
    let out = unit(&lab, &root, "i", &["--only", "test_spin", "--instructions", "100000"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("FAILED   tests/test_spin.lua raised: "), "{}", text(&out.stderr));
    let out = unit(&lab, &root, "a", &["--only", "test_calc", "--arg", "third", "--arg", "-4"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let log = std::fs::read_dir(lab.path("a/files")).unwrap().next().unwrap().unwrap().path();
    assert!(std::fs::read_to_string(log).unwrap().contains("args: first second third -4\n"));
    // A run still going at its deadline is the guard's to stop: STOPPED, 75.
    let out = unit(&lab, &root, "d", &["--only", "test_spin", "--timeout", "60", "--deadline", "1"]);
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let report = report_of(&lab, "d");
    assert_eq!(report["checks"][0]["name"], "unit");
    assert_eq!(report["checks"][0]["status"], "STOPPED");
    assert_eq!(report["checks"][1]["status"], "STOPPED");
    // The pz environment with no install where one was named: NOT RUN, 75.
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap().replace("kahlua2", "pz");
    std::fs::write(root.join("stagehand.toml"), toml).unwrap();
    std::fs::create_dir_all(lab.path("nogame")).unwrap();
    let out = lab
        .cmd()
        .arg("unit")
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("n"))
        .arg("--game")
        .arg(lab.path("nogame"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    assert_eq!(report_of(&lab, "n")["checks"][0]["status"], "NOT RUN");
}

#[cfg(target_os = "linux")]
#[test]
fn interrupting_a_unit_run_stops_it_and_exits_130() {
    let lab = Lab::quick(20.0);
    let root = unit_project(&lab, "");
    let child = lab
        .cmd()
        .arg("unit")
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("e"))
        .args(["--workers", "1", "--timeout", "60"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    lab.spawned.borrow_mut().push(child.id());
    // Once it is in the file that never ends (tests are taken in path order: calc, fails, lua51, spin).
    let log = lab.path("e/unit.log");
    wait_for(|| std::fs::read_to_string(&log).ok().filter(|t| t.contains("lua 5.1 require")), Duration::from_secs(30))
        .expect("the run reached its fourth file");
    std::thread::sleep(Duration::from_millis(300));
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    let (out, _) = finish(child, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert_eq!(report_of(&lab, "e")["checks"][0]["status"], "STOPPED");
}

#[test]
fn unit_in_pz_finds_a_tests_own_double_before_the_games_module() {
    let lab = Lab::quick(20.0);
    if !lab.cmd().arg("game").output().unwrap().status.success() {
        eprintln!("skipped: no installed game");
        return;
    }
    let root = unit_project(&lab, "");
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap().replace("kahlua2", "pz");
    std::fs::write(root.join("stagehand.toml"), toml).unwrap();
    // The game has media/lua/shared/luautils.lua; a double of that name beside the test comes first.
    std::fs::create_dir_all(root.join("tests/doubles")).unwrap();
    std::fs::write(root.join("tests/doubles/luautils.lua"), "return { double = true }\n").unwrap();
    std::fs::write(
        root.join("tests/doubles/test_double.lua"),
        "assert(require('luautils').double, 'the game module came first')\n",
    )
    .unwrap();
    let out = unit(&lab, &root, "e", &[root.join("tests/doubles/test_double.lua").to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// A project whose unit tests have the game's doubles, over the fake install (`fake_game::install`): what each class
/// and global is, written out there, is what the test below expects.
fn doubles_project(lab: &Lab, doubles: bool) -> (PathBuf, PathBuf) {
    let game = lab.path("fakegame");
    fake_game::install(&game);
    let root = lab.path("dblproj");
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::create_dir_all(root.join("mod")).unwrap();
    std::fs::write(
        root.join("stagehand.toml"),
        format!("[mod]\nsource = \"mod\"\n\n[unit]\ntests = [\"tests/test_*.lua\"]\nenvironment = \"kahlua2\"\ndoubles = {doubles}\n"),
    )
    .unwrap();
    (root, game)
}

fn unit_with_game(lab: &Lab, root: &Path, game: &Path, evidence: &str) -> Output {
    lab.cmd()
        .arg("unit")
        .arg("--root")
        .arg(root)
        .arg("--evidence")
        .arg(lab.path(evidence))
        .arg("--game")
        .arg(game)
        .output()
        .unwrap()
}

#[test]
fn doubles_can_only_be_what_the_game_has() {
    let lab = Lab::quick(20.0);
    let (root, game) = doubles_project(&lab, true);
    std::fs::write(
        root.join("tests/test_doubles.lua"),
        r#"
local D = require "stagehand/doubles"
local function raises(text, f, ...)
    local ok, e = pcall(f, ...)
    assert(not ok, "it did not raise: " .. text)
    assert(string.find(tostring(e), text, 1, true), "raised " .. tostring(e) .. ", wanted " .. text)
end
-- An instance: its stubs, a real method left unstubbed raising when called, a name the class lacks reading as nil.
local item = D.double("Item", { getType = "Axe", name = "axe", equals = true })
assert(item:getType() == "Axe" and item:name() == "axe" and item:equals() == true)
assert(type(item) == "userdata", "a double is userdata, as the game's Java objects are")
-- Its metatable's __index is a table of its methods, where a method may be hooked as mods hook the game's.
getmetatable(item).__index.hooked = function() return "hooked" end
assert(item:hooked() == "hooked")
raises("Item:getName was called, but this double does not stub it", getmetatable(item).__index.getName)
raises("Item:getName was called, but this double does not stub it", function() return item:getName() end)
assert(item.nothing == nil)
raises("Item has no method getTyp (did you mean getType?)", D.double, "Item", { getTyp = 1 })
raises("the game exposes no class Iten (did you mean Item?)", D.double, "Iten", {})
raises("Item has no method hiddenOne", D.double, "Item", { hiddenOne = 1 })
raises("Item has no method wait", D.double, "Item", { wait = 1 })
raises("the game exposes no class Thing", D.double, "Thing", {})
raises("the game exposes no class Plain", D.double, "Plain", {})
raises("the game exposes no class Drink", D.double, "Drink", {})
raises("the game exposes no class DebugOnly", D.double, "DebugOnly", {})
item.getWeight = function() return 3 end
assert(item:getWeight() == 3)
raises("Item has no method getWieght", function() item.getWieght = 1 end)
-- What it is: instanceof knows only the classes Kahlua exposes.
raises("Food names several of the game's classes, so give one by its full name: zombie.inventory.Food, zombie.scripting.ItemKey.Food", D.double, "Food", {})
local food = D.double("zombie.inventory.Food", { getHunger = 5 })
assert(food:getHunger() == 5 and D.instanceof(food, "Food") and D.instanceof(food, "Item"))
assert(D.instanceof(item, "Item") and not D.instanceof(item, "Food"))
assert(not D.instanceof(item, "Thing") and not D.instanceof(item, "Named") and not D.instanceof(item, "Object"))
assert(not D.instanceof({}, "Item") and not D.instanceof(nil, "Item"))
-- A class whose supertype is nowhere takes any stub.
assert(D.checked("Holder") == false and D.checked("Item") == true)
assert(D.double("Holder", { anything = 1 }):anything() == 1)
-- The class's table: static methods, static fields as values, `new` where it has a public constructor.
local made = D.double("Item", {})
D.class("Item", { create = "created", LIMIT = 7, new = function() return made end })
assert(Item.create() == "created" and Item.LIMIT == 7 and Item.new() == made)
raises("Item.make was called, but this double does not stub it", function() return Item.make() end)
raises("Item has no static method or field nope", D.class, "Item", { nope = 1 })
raises("Item has no static method or field invented", function() Item.invented = 1 end)
raises("Gadget has no static method or field new", D.class, "Gadget", { new = 1 })
-- A class's table at its full name, a nested class's inside its outer class's, and the simple name only where one
-- class has it.
D.class("zombie.scripting.ItemKey.Food", { APPLE = "apple" })
D.class("ItemKey", { NAME = "key" })
assert(ItemKey.NAME == "key" and ItemKey.Food.APPLE == "apple" and zombie.scripting.ItemKey.Food.APPLE == "apple")
assert(rawget(_G, "Food") == nil, "Food is two classes' simple name")
-- Globals: only the game's, and the rest raising once strict.
D.stub("getPlayer", function() return "player" end)
assert(getPlayer() == "player")
raises("the game has no global getPlayr (did you mean getPlayer?)", D.stub, "getPlayr", 1)
D.stub("Events", { OnTick = {} })
D.stub("Hook", {})
D.strict()
raises("getSpecificPlayer is the game's, but this test did not stub it", function() return getSpecificPlayer(0) end)
assert(type(Events) == "table" and rawget(_G, "actual") == nil, "strict leaves the tables the game's Java sets")
assert(getPlayer() == "player")
local listed = table.concat(D.methods("List"), ",")
assert(listed == "equals,get,hashCode,notifyAll,size,toString", listed)
assert(D.has("Item", "getName") and not D.has("Item", "secret"))
assert(D.double("Secret", { reveal = 1 }):reveal() == 1)
raises("Secret has no method other", D.double, "Secret", { other = 1 })
print("doubles ok")
"#,
    )
    .unwrap();
    let out = unit_with_game(&lab, &root, &game, "e");
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stderr), text(&out.stdout));
    assert!(text(&out.stderr).contains("PASSED   tests/test_doubles.lua doubles ok"), "{}", text(&out.stderr));
}

#[test]
fn doubles_are_asked_for_and_need_the_games_jar() {
    let lab = Lab::quick(20.0);
    let (root, game) = doubles_project(&lab, false);
    std::fs::write(root.join("tests/test_ask.lua"), "require 'stagehand/doubles'\n").unwrap();
    let out = unit_with_game(&lab, &root, &game, "off");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("`doubles = true` in stagehand.toml's [unit]"), "{}", text(&out.stderr));
    let toml =
        std::fs::read_to_string(root.join("stagehand.toml")).unwrap().replace("doubles = false", "doubles = true");
    std::fs::write(root.join("stagehand.toml"), toml).unwrap();
    // A jar that is there but is not the game's: a failure, not a missing install.
    std::fs::create_dir_all(lab.path("badjar")).unwrap();
    std::fs::write(lab.path("badjar/projectzomboid.jar"), "not a jar").unwrap();
    let out = unit_with_game(&lab, &root, &lab.path("badjar"), "badjar-run");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let report = report_of(&lab, "badjar-run");
    assert_eq!(report["checks"][0]["status"], "FAILED");
    assert!(report["checks"][0]["detail"].as_str().unwrap().contains("could not be read"));
    std::fs::create_dir_all(lab.path("nojar")).unwrap();
    let out = unit_with_game(&lab, &root, &lab.path("nojar"), "nojar-run");
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let report = report_of(&lab, "nojar-run");
    assert_eq!(report["checks"][0]["status"], "NOT RUN");
    assert!(report["checks"][0]["detail"].as_str().unwrap().contains("holds no projectzomboid.jar"));
}

/// A project reading facts from the fake `zombie/Rules` (`fake_game::rules_class`): what each value and fingerprint
/// is follows from that class's own description. Its unit test loads the generated module in Kahlua and checks each
/// value against what that description gives.
fn facts_project(lab: &Lab) -> PathBuf {
    let root = lab.path("factsproj");
    std::fs::create_dir_all(root.join("mod")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(
        root.join("stagehand.toml"),
        r#"[mod]
source = "mod"

[unit]
tests = ["tests/test_*.lua"]
roots = ["lua"]
environment = "kahlua2"
pass = "^facts load$"

[facts]
module = "lua/Facts.lua"
fingerprints = "facts/fingerprints.txt"

[[facts.value]]
name = "bite.reach"
field = "zombie.Rules.REACH"
[[facts.value]]
name = "bite.label"
field = "zombie.Rules.LABEL"
[[facts.value]]
name = "flags.on"
field = "zombie.Rules.ON"
[[facts.value]]
name = "flags.quote"
field = "zombie.Rules.QUOTE"
[[facts.value]]
name = "flags.negzero"
field = "zombie.Rules.NEG_ZERO"
[[facts.value]]
name = "door.break"
field = "zombie.Rules.COUNT"
[[facts.value]]
name = "formula.second"
method = "zombie.Rules.formula"
literal = 1
[[facts.value]]
name = "concat.width"
method = "zombie.Rules.named"
literal = 0
[[facts.value]]
name = "crit.delay"
xml = "AnimSets/player/melee/heavy/Crit.xml"
path = "m_Events[m_EventName=SetMeleeDelay]/m_ParameterValue"
[[facts.value]]
name = "crit.speed"
xml = 'AnimSets\player/melee\heavy\Crit.xml'
path = "m_SpeedScale"
[[facts.value]]
name = "crit.attack"
xml = "AnimSets/player/melee/heavy/Crit.xml"
path = "m_Events[0]/m_ParameterValue"
as = "boolean"
[[facts.value]]
name = "motion"
xml = "AnimSets/Defaults.xml"
path = "MotionScale"
[[facts.value]]
name = "axe.damage"
script = "Base.Axe"
key = "MaxDamage"
[[facts.value]]
name = "axe.sound"
script = "Base.Axe"
key = "SwingSound"
[[facts.value]]
name = "axe.capacity"
script = "Base.Axe"
key = "component FluidContainer/Capacity"
[[facts.value]]
name = "ui.type"
translation = "IGUI_Type"
[[facts.value]]
name = "ui.shared"
translation = "Base.Sharedé"
file = "ItemName"

[[facts.watch]]
code = "zombie.Rules.formula"
note = "the formula's numbers (Facts.formula)"
[[facts.watch]]
code = "zombie.Rules.steady"
note = "the steady path"
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("tests/test_facts.lua"),
        r#"local F = require "Facts"
assert(F.bite.reach == 12079596 / 16777216, "reach")
assert(F.bite.label == "bite", "label")
assert(F.flags.on == true, "a boolean")
assert(F.flags.quote == "a\"b\\\tc\1d", "escapes")
assert(F.flags.negzero == 0 and 1 / F.flags.negzero == -math.huge, "a negative zero")
assert(F.door["break"] == 3, "a reserved word")
assert(F.formula.second == 40, "formula")
assert(F.concat.width == 5, "concat")
assert(F.crit.delay == "20" and F.crit.speed == "0.80" and F.crit.attack == true and F.motion == 13421773 / 8388608, "anim sets")
assert(F.axe.damage == 2 and F.axe.sound == "AxeSwing" and F.axe.capacity == 13, "scripts")
assert(F.ui.type == "Item" and F.ui.shared == ARGS[1], "translations")
print("facts load")
"#,
    )
    .unwrap();
    root
}

/// The game's data files the facts project reads, beside the fake jar: an AnimSet node that extends another (by a path
/// up a folder) and lays one event over it by its x_name, the AnimSets' defaults, a script with a comment holding
/// braces and a component inside an item, and two translation files that give one key different texts.
fn facts_media(game: &Path) {
    let media = game.join("media");
    let write = |path: &str, text: &str| {
        let full = media.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    };
    write(
        "AnimSets/Defaults.xml",
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Defaults>\n\t<MotionScale>1.6</MotionScale>\n\t<RotationScale>1</RotationScale>\n</Defaults>\n",
    );
    write(
        "AnimSets/player/melee/Base.xml",
        "<animNode>\n\t<m_Name>Base</m_Name>\n\t<m_SpeedScale>0.80</m_SpeedScale>\n\
         \t<m_Events x_name=\"a\">\n\t\t<m_EventName>SetMeleeDelay</m_EventName><m_TimePc>0.33</m_TimePc>\n\t\t<m_ParameterValue>12</m_ParameterValue>\n\t</m_Events>\n\
         \t<m_Events x_name=\"b\">\n\t\t<m_EventName>AttackAnim</m_EventName><m_TimePc>0.1</m_TimePc>\n\t\t<m_ParameterValue>TRUE</m_ParameterValue>\n\t</m_Events>\n\
         </animNode>\n",
    );
    write(
        "AnimSets/player/melee/heavy/Crit.xml",
        "<animNode x_extends=\"../Base.xml\">\n\t<m_Name>Crit</m_Name>\n\
         \t<m_Events x_name=\"a\">\n\t\t<m_ParameterValue>20</m_ParameterValue>\n\t</m_Events>\n</animNode>\n",
    );
    write(
        "scripts/items/weapons.txt",
        " } module Base\n{\n    /* a comment, { with braces }, */\n    item Axe\n    {\n        MaxDamage = 2.0,\n\
         \x20       SwingSound = AxeSwing,\n        component\x0bFluidContainer\n        {\n            Capacity = 13,\n        }\n    }\n}\n",
    );
    // The first token of the trimmed module begins with '{'. ScriptParser skips its first brace
    // and returns "{{}" and "} item Axe {...}", neither of which registers another Axe.
    write("scripts/odd.txt", "module Base { {{}} item Axe { MaxDamage=8, } }");
    write("scripts/backup-tempNotWorking-copy/items.txt", "module Base { item Axe { MaxDamage=9, } }");
    write("lua/shared/Translate/EN/IG_UI.json", "{\n    \"IGUI_Type\": \"Item\",\n    \"Base.Sharedé\": \"A\"\n}\n");
    write("lua/shared/Translate/EN/ItemName.json", "{\n    \"Base.Sharedé\": \"Catégorie\"\n}\n");
}

fn facts(lab: &Lab, root: &Path, game: &Path, args: &[&str]) -> Output {
    lab.cmd().arg("facts").arg("--root").arg(root).arg("--game").arg(game).args(args).output().unwrap()
}

#[test]
fn facts_are_written_checked_and_stop_at_engine_code_not_as_recorded_until_accepted() {
    let lab = Lab::quick(20.0);
    let root = facts_project(&lab);
    let game = lab.path("rulesgame");
    fake_game::facts_install(&game, 0, None);
    facts_media(&game);
    let (module_path, prints_path) = (root.join("lua/Facts.lua"), root.join("facts/fingerprints.txt"));

    // Watched code no fingerprint records yet is read first, and accepted.
    let out = facts(&lab, &root, &game, &[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("zombie.Rules.steady is not fingerprinted yet: the steady path"), "{stderr}");
    assert!(
        stderr.contains("zombie.Rules.named is not fingerprinted yet: the facts values read from its literals: concat.width (literal 0)"),
        "{stderr}"
    );
    assert!(!module_path.exists() && !prints_path.exists(), "nothing written");
    let out = facts(&lab, &root, &game, &["--accept-engine"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let module = std::fs::read_to_string(&module_path).unwrap();
    assert!(module.is_ascii(), "facts modules can ship with ascii_lua enabled");
    for line in [
        "reach = 0.7200000286102295, -- zombie.Rules.REACH",
        "label = \"bite\", -- zombie.Rules.LABEL",
        "on = true, -- zombie.Rules.ON",
        "[\"break\"] = 3, -- zombie.Rules.COUNT",
        "second = 40, -- zombie.Rules.formula, literal 1",
        "delay = \"20\", -- AnimSets/player/melee/heavy/Crit.xml: m_Events[m_EventName=SetMeleeDelay]/m_ParameterValue",
        "speed = \"0.80\", -- AnimSets/player/melee/heavy/Crit.xml: m_SpeedScale",
        "attack = true, -- AnimSets/player/melee/heavy/Crit.xml: m_Events[0]/m_ParameterValue",
        "motion = 1.600000023841858, -- AnimSets/Defaults.xml: MotionScale",
        "damage = 2, -- item Base.Axe: MaxDamage",
        "sound = \"AxeSwing\", -- item Base.Axe: SwingSound",
        "capacity = 13, -- item Base.Axe: component FluidContainer/Capacity",
        "type = \"Item\", -- EN/IG_UI.json: IGUI_Type",
        "shared = \"Cat\\195\\169gorie\", -- EN/ItemName.json: Base.Shared\\u{e9}",
    ] {
        assert!(module.contains(line), "{line} in {module}");
    }
    let prints = std::fs::read_to_string(&prints_path).unwrap();
    assert!(prints.contains("zombie.Rules.steady ") && prints.contains("  the steady path"), "{prints}");
    assert_eq!(facts(&lab, &root, &game, &["--check"]).status.code(), Some(0));
    // The module loads in Kahlua and holds what the class gives.
    let out = lab
        .cmd()
        .arg("unit")
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("unit-facts"))
        .args(["--arg", "Catégorie"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));

    // The same code rebuilt (another constant pool, ldc_w for ldc, line numbers, the bootstrap table shifted).
    fake_game::facts_install(&game, 1, None);
    let out = facts(&lab, &root, &game, &["--check"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    // formula's code changed: named with its note, and nothing written until accepted.
    fake_game::facts_install(&game, 2, None);
    let out = facts(&lab, &root, &game, &[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("zombie.Rules.formula changed") && stderr.contains("the formula's numbers (Facts.formula)"),
        "{stderr}"
    );
    assert!(!stderr.contains("zombie.Rules.steady changed"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&module_path).unwrap(), module, "nothing written");
    assert_eq!(facts(&lab, &root, &game, &["--check"]).status.code(), Some(1));
    let out = facts(&lab, &root, &game, &["--accept-engine"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("accepted zombie.Rules.formula changed"), "{}", text(&out.stdout));
    let module = std::fs::read_to_string(&module_path).unwrap();
    assert!(module.contains("second = 41,"), "{module}");
    assert_eq!(facts(&lab, &root, &game, &["--check"]).status.code(), Some(0));

    // A method read only for a value is watched too: its call site's recipe changed (build 4, on build 2's code
    // otherwise as it was: the fake's builds are each one change from build 0, so formula is back to 40 as well).
    fake_game::facts_install(&game, 4, None);
    let out = facts(&lab, &root, &game, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("zombie.Rules.named changed"), "{}", text(&out.stderr));
    assert_eq!(facts(&lab, &root, &game, &["--accept-engine"]).status.code(), Some(0));

    // A module edited by hand is not what the game gives.
    std::fs::write(&module_path, "return {}\n").unwrap();
    let out = facts(&lab, &root, &game, &["--check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("Facts.lua is not what the game gives now"), "{}", text(&out.stderr));
    assert_eq!(facts(&lab, &root, &game, &[]).status.code(), Some(0));

    // A note changed in stagehand.toml leaves the fingerprints file out of date though no code changed.
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap();
    std::fs::write(root.join("stagehand.toml"), toml.replace("the steady path", "the steady path, again")).unwrap();
    let out = facts(&lab, &root, &game, &["--check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("fingerprints.txt is not what stagehand.toml gives now"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(facts(&lab, &root, &game, &[]).status.code(), Some(0), "a note needs no accepting");
    assert_eq!(facts(&lab, &root, &game, &["--check"]).status.code(), Some(0));

    // A fingerprints file gone is no way past the gate: every watched code is new again.
    std::fs::remove_file(&prints_path).unwrap();
    let out = facts(&lab, &root, &game, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("is not fingerprinted yet"), "{}", text(&out.stderr));
    assert!(!prints_path.exists());
    assert_eq!(facts(&lab, &root, &game, &["--accept-engine"]).status.code(), Some(0));

    // Watched code the game no longer has stops every run, accepted or not, until its watch moves.
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap();
    std::fs::write(root.join("stagehand.toml"), toml.replace("zombie.Rules.steady", "zombie.Rules.vanished")).unwrap();
    // This install has no Java runtime beside its jar, so the code may be the runtime's: said so.
    let out = facts(&lab, &root, &game, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr)
            .contains("zombie.Rules.vanished is not in the game's jar, and the install has no Java runtime"),
        "{}",
        text(&out.stderr)
    );
    let object = fake_game::Class {
        access: fake_game::PUBLIC,
        name: "java/lang/Object",
        super_class: None,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
    };
    std::fs::create_dir_all(game.join("jre64/lib")).unwrap();
    fake_game::jimage(
        &game.join("jre64/lib/modules"),
        &[("java.base", "java/lang/Object", fake_game::class_file(&object))],
    );
    for args in [&[][..], &["--accept-engine"], &["--check"]] {
        let out = facts(&lab, &root, &game, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            text(&out.stderr).contains("zombie.Rules.vanished is gone from the game: the steady path"),
            "{}",
            text(&out.stderr)
        );
    }
    std::fs::write(root.join("stagehand.toml"), toml).unwrap();

    // The fingerprints kept where the module's own temporary file would once have gone: both survive the write.
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap();
    std::fs::write(root.join("stagehand.toml"), toml.replace("\"facts/fingerprints.txt\"", "\"lua/Facts.tmp\""))
        .unwrap();
    assert_eq!(facts(&lab, &root, &game, &["--accept-engine"]).status.code(), Some(0));
    assert!(root.join("lua/Facts.tmp").exists() && module_path.exists());
    assert_eq!(facts(&lab, &root, &game, &["--check"]).status.code(), Some(0));
    std::fs::write(root.join("stagehand.toml"), &toml).unwrap();

    // A configuration the files could not hold is refused: a note over two lines, one file for both.
    for (from, to, said) in [
        ("note = \"the formula's numbers", "note = \"the formula's\\nnumbers", "a note is one line"),
        ("module = \"lua/Facts.lua\"", "module = \"facts/fingerprints.txt\"", "one file for both"),
    ] {
        std::fs::write(root.join("stagehand.toml"), toml.replace(from, to)).unwrap();
        let out = facts(&lab, &root, &game, &[]);
        assert_eq!(out.status.code(), Some(1), "{to}");
        assert!(text(&out.stderr).contains(said), "{}", text(&out.stderr));
    }
    std::fs::write(root.join("stagehand.toml"), &toml).unwrap();

    // A game file's value that is not one: refused, naming the value and why.
    for (from, to, said) in [
        (
            "file = \"ItemName\"\n",
            "",
            "Base.Sharedé has no translation prefix; name its game translation table with `file`",
        ),
        ("key = \"SwingSound\"", "key = \"SwingSound\"\nas = \"number\"", "\"AxeSwing\" is not a number"),
        (
            "path = \"m_SpeedScale\"",
            "path = \"m_Events\"",
            "AnimSets/player/melee/heavy/Crit.xml: m_Events: m_Events matches 2 elements in <animNode>",
        ),
        ("key = \"MaxDamage\"", "key = \"MaxDamage\"\nliteral = 1", "`literal` does not go with this kind of value"),
    ] {
        std::fs::write(root.join("stagehand.toml"), toml.replace(from, to)).unwrap();
        let out = facts(&lab, &root, &game, &["--check"]);
        assert_eq!(out.status.code(), Some(1), "{to}");
        assert!(text(&out.stderr).contains(said), "{said} in {}", text(&out.stderr));
    }
    std::fs::write(root.join("stagehand.toml"), &toml).unwrap();

    // Watched code needs somewhere to keep its fingerprints.
    let toml = std::fs::read_to_string(root.join("stagehand.toml")).unwrap();
    std::fs::write(root.join("stagehand.toml"), toml.replace("fingerprints = \"facts/fingerprints.txt\"\n", ""))
        .unwrap();
    let out = facts(&lab, &root, &game, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("names no `fingerprints` file"), "{}", text(&out.stderr));
    std::fs::write(root.join("stagehand.toml"), toml).unwrap();

    // No install: not run.
    std::fs::create_dir_all(lab.path("nogame")).unwrap();
    assert_eq!(facts(&lab, &root, &lab.path("nogame"), &[]).status.code(), Some(75));
}

#[test]
fn file_only_facts_require_the_reader_code_to_be_accepted() {
    let lab = Lab::quick(20.0);
    let root = lab.path("file-facts");
    let game = lab.path("game");
    std::fs::create_dir_all(root.join("mod")).unwrap();
    facts_media(&game);
    for (source, class, method) in [
        ("xml = 'AnimSets/Defaults.xml'\npath = 'MotionScale'", "zombie/util/PZXmlUtil", "parseXml"),
        ("xml = 'AnimSets/Defaults.xml'\npath = 'MotionScale'", "zombie/ZomboidFileSystem", "searchFolders"),
        (
            "xml = 'AnimSets/player/melee/heavy/Crit.xml'\npath = 'm_SpeedScale'",
            "zombie/core/skinnedmodel/advancedanimation/AnimNode",
            "<xml-binding>",
        ),
        ("script = 'Base.Axe'\nkey = 'MaxDamage'", "zombie/scripting/ScriptParser", "stripComments"),
        ("translation = 'IGUI_Type'", "zombie/core/Translator", "formatFixer"),
    ] {
        let module = root.join("Facts.lua");
        let fingerprints = root.join("prints.txt");
        let config = |fingerprints: &str| {
            format!(
                "[mod]\nsource = 'mod'\n[facts]\nmodule = 'Facts.lua'\n{fingerprints}\n[[facts.value]]\nname = 'value'\n{source}\n"
            )
        };
        let toml = root.join("stagehand.toml");
        std::fs::write(&toml, config("")).unwrap();
        fake_game::facts_install(&game, 0, None);
        let out = facts(&lab, &root, &game, &["--accept-engine"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(text(&out.stderr).contains("names no `fingerprints` file"), "{}", text(&out.stderr));
        assert!(!module.exists());

        std::fs::write(&toml, config("fingerprints = 'prints.txt'")).unwrap();
        let watched = format!("{}.{method}", class.replace('/', "."));
        for args in [&[][..], &["--check"]] {
            let out = facts(&lab, &root, &game, args);
            assert_eq!(out.status.code(), Some(1));
            assert!(
                text(&out.stderr).contains(&format!("{watched} is not fingerprinted yet")),
                "{}",
                text(&out.stderr)
            );
            assert!(!module.exists() && !fingerprints.exists());
        }
        let out = facts(&lab, &root, &game, &["--accept-engine"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let values = std::fs::read(&module).unwrap();
        let accepted = std::fs::read(&fingerprints).unwrap();
        assert_eq!(facts(&lab, &root, &game, &["--check"]).status.code(), Some(0));

        fake_game::facts_install(&game, 0, Some((class, method)));
        for args in [&[][..], &["--check"]] {
            let out = facts(&lab, &root, &game, args);
            assert_eq!(out.status.code(), Some(1));
            assert!(text(&out.stderr).contains(&format!("{watched} changed")), "{}", text(&out.stderr));
            assert_eq!(std::fs::read(&module).unwrap(), values);
            assert_eq!(std::fs::read(&fingerprints).unwrap(), accepted);
        }
        assert_eq!(facts(&lab, &root, &game, &["--accept-engine"]).status.code(), Some(0));
        assert_eq!(facts(&lab, &root, &game, &["--check"]).status.code(), Some(0));
        std::fs::remove_file(module).unwrap();
        std::fs::remove_file(fingerprints).unwrap();
    }
}

#[path = "cli/calibration.rs"]
mod calibration;

#[path = "cli/replay.rs"]
mod replay;

#[cfg(target_os = "linux")]
#[path = "cli/session_interrupt.rs"]
mod session_interrupt;

#[test]
fn the_client_fixture_sets_the_chat_identity_before_each_initialization() {
    let lab = Lab::quick(20.0);
    let root = unit_project(&lab, "");
    std::fs::write(
        root.join("mod/lua/StagehandClient.lua"),
        include_str!("../../../fixtures/StagehandLab/common/media/lua/client/StagehandClient.lua"),
    )
    .unwrap();
    std::fs::write(
        root.join("tests/test_identity.lua"),
        r#"
local hooks = {}
Events = setmetatable({}, { __index = function(_, event)
    return { Add = function(fn) hooks[event] = fn end }
end })
Stagehand = { register = function() end }
ISBaseTimedAction = { derive = function() return {} end }
local function character()
    return { username = "Bob", setUsername = function(self, name) self.username = name end }
end
local loading, created, other = character(), character(), character()
function getPlayer() return loading end
function getClientUsername() return "Lab Friend One" end
require "StagehandClient"
hooks.OnGameTimeLoaded()
assert(loading.username == "Lab Friend One")
hooks.OnCreatePlayer(0, created)
assert(created.username == "Lab Friend One")
hooks.OnCreatePlayer(1, other)
assert(other.username == "Bob")
"#,
    )
    .unwrap();
    let out = unit(&lab, &root, "identity", &["--only", "test_identity"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn session_and_scenario_resolve_the_roster_before_startup() {
    let lab = Lab::quick(20.0);
    std::fs::write(
        lab.path("stagehand.toml"),
        "[mod]\nsource='mod'\n[session]\nclients=[{username='Lab Friend One'}, {role='user', username='Sender'}]\n",
    )
    .unwrap();
    std::fs::write(
        lab.path("whisper.toml"),
        "name='whisper'\n[session]\nclients=[{username='Peer'}, {role='gm'}, {role='admin'}]\n",
    )
    .unwrap();
    for (args, count) in [
        (vec!["session", "--root", "."], 2),
        (vec!["scenario", "--root", ".", "whisper.toml"], 3),
        (vec!["session", "--client", "user:Lab Friend One", "--client", "user:Sender"], 2),
        (vec!["scenario", "--client", "observer:Other", "whisper.toml"], 1),
    ] {
        let out = lab.cmd().args(args).args(["--clients", "4", "--evidence", "ev"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(text(&out.stderr).contains(&format!("roster names {count} clients")), "{}", text(&out.stderr));
        assert!(!lab.path("ev").exists());
    }

    // A scenario with no roster, or an empty one, plays under the session's: here the project's two. Rosters
    // making the same accounts are one roster (an unnamed second client is labplayer1); others are refused.
    std::fs::write(lab.path("plain.toml"), "name='plain'\n").unwrap();
    std::fs::write(lab.path("empty.toml"), "name='empty'\n[session]\nclients=[]\n").unwrap();
    std::fs::write(
        lab.path("same.toml"),
        "name='same'\n[session]\nclients=[{username='Peer'}, {role='gm', username='labplayer1'}, {role='admin'}]\n",
    )
    .unwrap();
    for (files, count) in [(vec!["plain.toml", "empty.toml"], 2), (vec!["whisper.toml", "same.toml", "plain.toml"], 3)]
    {
        let out = lab
            .cmd()
            .args(["scenario", "--root", "."])
            .args(files)
            .args(["--clients", "4", "--evidence", "ev"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(text(&out.stderr).contains(&format!("roster names {count} clients")), "{}", text(&out.stderr));
    }
    std::fs::write(lab.path("other.toml"), "name='other'\n[session]\nclients=[{username='Someone'}]\n").unwrap();
    let out = lab.run(&["scenario", "--root", ".", "whisper.toml", "other.toml", "--evidence", "ev"]);
    assert!(text(&out.stderr).contains("must request the same roster"), "{}", text(&out.stderr));
    // The command line's roster wins over scenarios that disagree.
    let out = lab.run(&[
        "scenario",
        "whisper.toml",
        "other.toml",
        "--client",
        "user:Carol",
        "--clients",
        "4",
        "--evidence",
        "ev",
    ]);
    assert!(text(&out.stderr).contains("roster names 1 clients"), "{}", text(&out.stderr));
    assert!(!lab.path("ev").exists());

    for (account, message) in [
        ("user:LABPLAYER1", "duplicate account"),
        ("user:Bad.Name", "invalid account"),
        ("user:AdminOne", "invalid account"),
        ("user:X", "invalid account"),
        ("user:Lab\nFriend", "invalid account"),
        ("user\nquit:Player", "invalid role"),
    ] {
        let out = lab.run(&["session", "--client", account, "--client", "user", "--evidence", "ev"]);
        assert!(text(&out.stderr).contains(message), "{}", text(&out.stderr));
    }
}

#[test]
fn a_fixed_tick_and_a_single_player_game_are_refused_where_they_cannot_be_played() {
    let lab = Lab::quick(20.0);
    std::fs::write(lab.path("x.toml"), "name='x'\n").unwrap();
    // Each refusal comes before anything starts, game or folder; the expected words are the request's own rules: in
    // multiplayer the server owns the clock, and one single-player game has one player and no accounts.
    for (args, message) in [
        (vec!["session", "--tick", "max"], "a fixed tick (max) needs a single-player session"),
        (vec!["session", "--director"], "--director requires a dedicated server with --clients 0"),
        (vec!["scenario", "--tick", "10", "x.toml"], "a fixed tick (10x) needs a single-player session"),
        (
            vec!["scenario", "--single-player", "--require-lockstep", "x.toml"],
            "--require-lockstep needs --single-player and a fixed --tick",
        ),
        (vec!["session", "--single-player", "--clients", "2"], "a single-player session has one player, not 2 clients"),
        (vec!["session", "--dice", "5"], "dice need the lab's agent in the game"),
    ] {
        let out = lab.cmd().args(&args).args(["--evidence", "ev"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", text(&out.stderr));
        assert!(text(&out.stderr).contains(message), "{args:?}: {}", text(&out.stderr));
        assert!(!lab.path("ev").exists());
    }
    // What is not a tick or a square, and a roster or a start where they mean nothing, the command line refuses.
    for (args, message) in [
        (vec!["session", "--tick", "0"], "a tick is `wall`, `max`, or game seconds per wall second from 0.05 to 10000"),
        (vec!["session", "--tick", "fast"], "a tick is `wall`, `max`"),
        (vec!["session", "--single-player", "--start", "10,20"], "a start is X,Y,Z (or MAP:X,Y,Z)"),
        (vec!["session", "--start", "10,20,0"], "--single-player"),
        (vec!["session", "--single-player", "--client", "user:Bob"], "cannot be used with"),
    ] {
        let out = lab.cmd().args(&args).args(["--evidence", "ev"]).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out.stderr));
        assert!(text(&out.stderr).contains(message), "{args:?}: {}", text(&out.stderr));
        assert!(!lab.path("ev").exists());
    }
    // A project's roster is multiplayer's: a single-player session leaves it out rather than refusing.
    std::fs::write(
        lab.path("stagehand.toml"),
        "[mod]\nsource='mod'\n[session]\nclients=[{username='A'}, {username='B'}]\n",
    )
    .unwrap();
    let out =
        lab.run(&["session", "--root", ".", "--single-player", "--tick", "max", "--evidence", "ev", "--game", "none"]);
    assert!(!text(&out.stderr).contains("roster"), "{}", text(&out.stderr));
    assert!(!text(&out.stderr).contains("single-player session has"), "{}", text(&out.stderr));
}

#[test]
fn an_option_of_sends_own_after_the_target_is_refused_rather_than_sent_as_part_of_the_command() {
    let lab = Lab::quick(20.0);
    // Refused before any session is looked for (there is none here), naming the word and where options go.
    for word in ["--timeout", "--timeout=60", "--evidence", "--evidence=ev"] {
        let out = lab.cmd().args(["send", "--evidence", "ev", "client0", "enter", word, "60"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{word}: {}", text(&out.stderr));
        let said = text(&out.stderr);
        assert!(said.contains(&format!("`{word}` after the target")), "{word}: {said}");
        assert!(said.contains("put send's options before the target"), "{word}: {said}");
    }
    // Before the target they are send's own, and a word that only contains one (a quoted chunk) is the command's.
    let out = lab
        .cmd()
        .args(["send", "--timeout", "1", "--evidence", "ev", "client0", "lua", "return 1 --timeout"])
        .output()
        .unwrap();
    assert!(text(&out.stderr).contains("no session in"), "{}", text(&out.stderr));
}
