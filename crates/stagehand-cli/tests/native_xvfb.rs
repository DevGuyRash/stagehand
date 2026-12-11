//! Named hosted gate for a real Xvfb and a synthetic X11 client. Never starts Java or Project Zomboid.
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;
const COLOR: [u8; 3] = [0x37, 0x6d, 0xa9];

struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            // Only our direct child. Stagehand's own Linux children have a parent-death signal.
            let _ = self.0.kill();
            let deadline = Instant::now() + Duration::from_secs(1);
            while let Ok(None) = self.0.try_wait() {
                if Instant::now() >= deadline {
                    eprintln!("native gate could not reap its killed child {}", self.0.id());
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn run(cmd: &mut Command, what: &str) -> Output {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect(what);
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what} timed out");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.wait_with_output().unwrap()
}

fn events(evidence: &Path) -> Vec<Value> {
    fs::read_to_string(evidence.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

fn status_text(out: &Output) -> String {
    format!("{}: {}\n{}", out.status, String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn command(bin: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear().env("PATH", "/usr/bin:/bin").env("HOME", home);
    cmd
}

// These files were created in this synthetic fixture, never in the user's game or session.
fn log_tail(path: &Path) -> String {
    const BYTES: u64 = 4096;
    let read = || -> std::io::Result<String> {
        let mut f = fs::File::open(path)?;
        f.seek(SeekFrom::Start(f.metadata()?.len().saturating_sub(BYTES)))?;
        let mut bytes = Vec::new();
        f.take(BYTES).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    read().unwrap_or_else(|error| format!("unavailable: {error}"))
}

fn stop_session(stagehand: &Path, home: &Path, evidence: &Path, owner: &mut Owned, owner_log: &Path) {
    let stop_log = owner_log.with_file_name("stop.log");
    let log = fs::File::create(&stop_log).unwrap();
    let mut stop = Owned(
        command(stagehand, home)
            .args(["stop", "--evidence"])
            .arg(evidence)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("start public stop for only the disposable test session"),
    );
    let diagnostics = || {
        format!(
            "stop log:\n{}\nowner log:\n{}\ncontrol close reason:\n{}\nevent tail:\n{}",
            log_tail(&stop_log),
            log_tail(owner_log),
            log_tail(&evidence.join("control/closed")),
            log_tail(&evidence.join("events.jsonl"))
        )
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        // Reap our session child while the separate CLI waits for it. A Linux zombie still has its start time.
        let owner_status = owner.0.try_wait().unwrap();
        let stop_status = stop.0.try_wait().unwrap();
        assert!(
            !stop_status.is_some_and(|status| !status.success()),
            "public stop failed (stop={stop_status:?}, owner={owner_status:?})\n{}",
            diagnostics()
        );
        if let (Some(owner_status), Some(stop_status)) = (owner_status, stop_status) {
            assert!(
                owner_status.success() && stop_status.success(),
                "owner={owner_status}, stop={stop_status}\n{}",
                diagnostics()
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "public stop or owned session cleanup timed out (stop={stop_status:?}, owner={owner_status:?})\n{}",
            diagnostics()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(log_tail(&evidence.join("control/closed")).trim(), "stopped on request", "{}", diagnostics());
    assert!(
        events(evidence).iter().any(|event| event["kind"] == "session-end" && event["source"] == "lab"),
        "the owner did not record cleanup completion\n{}",
        diagnostics()
    );
}

fn screenshot(bin: &Path, home: &Path, evidence: &Path) -> Output {
    run(
        command(bin, home).args(["send", "--evidence"]).arg(evidence).args([
            "--timeout",
            "8",
            "lab",
            "screenshot",
            "client0",
        ]),
        "capture only the owned synthetic framebuffer",
    )
}

fn validate_pixels(data: &[u8]) {
    let field = |n: usize| u32::from_be_bytes(data[n * 4..n * 4 + 4].try_into().unwrap());
    assert_eq!((field(1), field(2), field(3), field(11)), (7, 2, 24, 32), "XWD version, ZPixmap, depth, BPP");
    assert_eq!((field(4), field(5)), (WIDTH, HEIGHT));
    assert_eq!((field(20), field(21)), (WIDTH, HEIGHT));
    assert!(field(7) <= 1, "XWD pixel byte order");
    let stride = usize::try_from(field(12)).unwrap();
    let pixels = usize::try_from(field(0) + 12 * field(19)).unwrap();
    assert_eq!(stride, WIDTH as usize * 4);
    assert_eq!(pixels + stride * HEIGHT as usize, data.len());
    let rgb_component = |pixel: u32, mask: u32| {
        assert_ne!(mask, 0);
        let shift = mask.trailing_zeros();
        let max = u64::from(mask >> shift);
        ((u64::from((pixel & mask) >> shift) * 255 + max / 2) / max) as u8
    };
    // Sample four interior areas away from a possible Xvfb cursor at center or top-left.
    for (x, y) in [(32, 32), (WIDTH - 32, 32), (32, HEIGHT - 32), (WIDTH - 32, HEIGHT - 32)] {
        let at = pixels + y as usize * stride + x as usize * 4;
        let bytes: [u8; 4] = data[at..at + 4].try_into().unwrap();
        let pixel = if field(7) == 0 { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) };
        assert_eq!([14, 15, 16].map(|i| rgb_component(pixel, field(i))), COLOR, "synthetic pixel at {x},{y}");
    }
}

fn verify_receipt(out: &Output, evidence: &Path, display: &str) -> (PathBuf, Vec<u8>, (u64, u64)) {
    assert!(out.status.success(), "{}", status_text(out));
    let body = std::str::from_utf8(&out.stdout).unwrap().trim_end().strip_prefix("ok ").unwrap();
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!(v["client"], "client0", "{v}");
    assert_eq!(v["display"], display, "{v}");
    assert_eq!(v["format"], "xwd", "{v}");
    assert_eq!(v["width"], WIDTH, "{v}");
    assert_eq!(v["height"], HEIGHT, "{v}");
    let relative = Path::new(v["path"].as_str().unwrap());
    let parts: Vec<_> = relative.components().collect();
    assert!(matches!(parts.as_slice(), [Component::Normal(dir), Component::Normal(_)] if *dir == "screenshots"));
    assert_eq!(relative.extension().and_then(|s| s.to_str()), Some("xwd"));
    let path = evidence.join(relative);
    let meta = fs::symlink_metadata(&path).unwrap();
    assert!(meta.is_file() && meta.nlink() == 1);
    assert_eq!(meta.mode() & 0o777, 0o600);
    let data = fs::read(&path).unwrap();
    assert_eq!(v["bytes"].as_u64(), Some(data.len() as u64));
    let sum = run(Command::new("/usr/bin/sha256sum").arg("--").arg(&path), "digest the saved synthetic XWD");
    assert!(sum.status.success(), "{}", status_text(&sum));
    let sum = std::str::from_utf8(&sum.stdout).unwrap().split_whitespace().next().unwrap();
    assert_eq!(v["sha256"].as_str(), Some(sum), "{v}");
    validate_pixels(&data);
    (path, data, (meta.dev(), meta.ino()))
}

#[test]
#[ignore = "explicit native-xvfb CI gate; requires Xvfb, xdotool, and the compiled synthetic X11 painter"]
fn native_private_xvfb_capture() {
    assert!(Path::new("/usr/bin/Xvfb").is_file(), "native gate requires Xvfb");
    assert!(Path::new("/usr/bin/xdotool").is_file(), "native gate requires xdotool preflight");
    let painter = PathBuf::from(std::env::var_os("STAGEHAND_XVFB_PAINTER").expect("compile the native test painter"))
        .canonicalize()
        .unwrap();
    let stagehand = Path::new(env!("CARGO_BIN_EXE_stagehand"));
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let leases = root.join("leases");
    let evidence = root.join("evidence");
    let game = root.join("no-game");
    fs::create_dir_all(home.join("Zomboid")).unwrap();
    fs::create_dir(&leases).unwrap();
    fs::create_dir_all(game.join("jre64/bin")).unwrap();
    fs::write(home.join("Zomboid/options.ini"), "termsOfServiceVersion=synthetic-fixture-only\n").unwrap();
    fs::write(game.join("projectzomboid.jar"), b"").unwrap();
    let java = game.join("jre64/bin/java");
    fs::copy(&painter, &java).unwrap();
    fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
    let empty_auth = root.join("empty-xauthority");
    OpenOptions::new().create_new(true).write(true).mode(0o600).open(&empty_auth).unwrap();
    fs::write(root.join("machine.toml"), "enforce = \"soft\"\n[memory]\npoll_ms = 100\n").unwrap();
    fs::write(root.join("available"), "32\n").unwrap();

    let owner_log = root.join("owner.log");
    let log = fs::File::create(&owner_log).unwrap();
    let mut owner = Owned(
        command(stagehand, &home)
            .current_dir(&root)
            .env("TMPDIR", &leases)
            .env("STAGEHAND_NATIVE_XVFB_ROOT", &root)
            .env("STAGEHAND_MACHINE", root.join("machine.toml"))
            .env("STAGEHAND_MACHINE_GIB", "64")
            .env("STAGEHAND_AVAILABLE_FILE", root.join("available"))
            .env("STAGEHAND_RUN_DIR", root.join("run"))
            .env("DISPLAY", "native-test-must-not-use-inherited-x")
            .env("XAUTHORITY", &empty_auth)
            .env("XAUTHLOCALHOSTNAME", "native-test-must-not-use-inherited-auth-host")
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_RUNTIME_DIR", root.join("not-a-runtime"))
            .env("WAYLAND_DISPLAY", "native-test-must-not-use-inherited-wayland")
            .env("WAYLAND_SOCKET", "9999")
            .args(["session", "--single-player", "--screenshots", "--window", "320x240", "--no-wait", "--game"])
            .arg(&game)
            .arg("--evidence")
            .arg(&evidence)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(40);
    while !events(&evidence).iter().any(|event| event["kind"] == "session-ready" && event["source"] == "lab") {
        assert!(owner.0.try_wait().unwrap().is_none(), "{}", fs::read_to_string(&owner_log).unwrap_or_default());
        assert!(Instant::now() < deadline, "native session did not start: {}", fs::read_to_string(&owner_log).unwrap());
        std::thread::sleep(Duration::from_millis(50));
    }
    let proof = fs::read_to_string(evidence.join("client0-cache/native-xvfb.proof")).unwrap();
    let [display, authority, pid]: [&str; 3] = proof.lines().collect::<Vec<_>>().try_into().unwrap();
    let pid: u32 = pid.parse().unwrap();
    let xvfb_started = start_time(pid).expect("the owned Xvfb is live");
    assert!(events(&evidence).iter().any(|row| row["kind"] == "spawn"
        && row["what"] == "display0"
        && row["pid"] == pid
        && row["display"] == display));
    let lease = Path::new(authority).parent().unwrap();
    assert_eq!(lease.parent(), Some(leases.as_path()));

    for (mode, auth, expected) in [
        ("authorized", Path::new(authority), "private X authorization accepted"),
        ("denied", empty_auth.as_path(), "private X authorization denied"),
    ] {
        let out = run(
            command(&painter, &home)
                .args(["--probe", mode])
                .arg(&evidence)
                .env("STAGEHAND_NATIVE_XVFB_ROOT", &root)
                .env("DISPLAY", display)
                .env("XAUTHORITY", auth)
                .env("XDG_SESSION_TYPE", "x11")
                .env("XDG_RUNTIME_DIR", lease.join("runtime")),
            "connect only to the recorded test Xvfb",
        );
        assert!(out.status.success(), "{}", status_text(&out));
        assert_eq!(std::str::from_utf8(&out.stdout).unwrap().trim_end(), expected);
    }

    let (first, data, inode) = verify_receipt(&screenshot(stagehand, &home, &evidence), &evidence, display);
    assert_eq!(first.file_name().and_then(|p| p.to_str()), Some("client0-000001.xwd"));
    let reserved = evidence.join("screenshots/client0-000002.xwd");
    fs::write(&reserved, b"native gate: must not replace").unwrap();
    let collision = screenshot(stagehand, &home, &evidence);
    assert_eq!(collision.status.code(), Some(1), "{}", status_text(&collision));
    let failure = std::str::from_utf8(&collision.stdout).unwrap().trim_end().strip_prefix("fail ").unwrap();
    assert_eq!(serde_json::from_str::<Value>(failure).unwrap()["code"], "artifact_io");
    assert_eq!(fs::read(&reserved).unwrap(), b"native gate: must not replace");
    let (later, _, _) = verify_receipt(&screenshot(stagehand, &home, &evidence), &evidence, display);
    assert_ne!(later, first);
    assert_ne!(later, reserved);
    let retained = fs::symlink_metadata(&first).unwrap();
    assert_eq!((retained.dev(), retained.ino()), inode);
    assert_eq!(fs::read(&first).unwrap(), data);
    assert_eq!(fs::read_dir(evidence.join("screenshots")).unwrap().count(), 3, "no staging entries");

    stop_session(stagehand, &home, &evidence, &mut owner, &owner_log);
    assert_ne!(start_time(pid), Some(xvfb_started), "the launched Xvfb remained alive");
    assert!(!lease.exists(), "framebuffer and private authority lease survived normal stop");
    assert!(first.is_file() && later.is_file(), "completed evidence must survive normal stop");
}
