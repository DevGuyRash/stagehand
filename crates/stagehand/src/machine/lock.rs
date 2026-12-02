//! The machine-wide lock every project's lab shares: heavy slots, plus other tools' lock files.
//!
//! Locks are the operating system's own (`flock` on Unix, `LockFileEx` on Windows), so a holder that dies releases
//! them and no stale lock is ever left. A run is admitted under a short admission lock: it counts the slots held now
//! (every slot file in the folder, so a run keeps counting in a slot that a closed window of the schedule opened) and
//! takes one only while fewer are held than the limits of the time allow. Other tools' lock files are taken shared, so
//! stagehand's own runs share them while a tool that takes its file exclusively waits for them all, and they for it.
//! Everything is taken with `try_lock` and given back at once if any part is busy, so two labs can never hold one part
//! each and wait for the other.

use super::config::{Config, Locks};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

/// Where the lock files are: `$STAGEHAND_RUN_DIR`, else the platform's per-user runtime folder.
pub fn run_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("STAGEHAND_RUN_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("stagehand").join("run")
    }
    #[cfg(target_os = "macos")]
    {
        std::env::temp_dir().join("stagehand")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir).join("stagehand"),
            None => std::env::temp_dir().join(format!("stagehand-{}", unsafe { libc::getuid() })),
        }
    }
}

/// Who holds a heavy slot (written beside its lock, as a lock on Windows keeps others from reading the file).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Holder {
    pub pid: u32,
    pub command: String,
    pub cwd: String,
    pub started_unix: u64,
}

/// What kept a run from taking the lock.
#[derive(Debug, Clone)]
pub enum Busy {
    /// Every heavy slot is held (by these, as far as their notes say).
    Slots(Vec<Option<Holder>>),
    /// Another tool holds this lock file.
    Extra(PathBuf),
    /// Another stagehand is being admitted, and has been for longer than a moment.
    Admission,
}

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Busy::Slots(holders) => {
                let who: Vec<String> = holders
                    .iter()
                    .map(|h| match h {
                        Some(h) => format!("pid {} ({})", h.pid, h.command),
                        None => "another run".into(),
                    })
                    .collect();
                write!(f, "every heavy slot is held: {}", who.join("; "))
            }
            Busy::Extra(path) => write!(f, "{} is held by another tool", path.display()),
            Busy::Admission => f.write_str("another stagehand holds the admission lock (one stopped mid-admission?)"),
        }
    }
}

/// The parts of the lock a run holds; dropping it gives them back.
pub struct Held {
    _files: Vec<File>,
    holder_note: Option<PathBuf>,
    /// Extra lock files that did not exist (and so could not be held).
    pub missing: Vec<PathBuf>,
    /// The minute of the day the run was admitted at, where the local time could be told: its limits are that
    /// minute's, the ones it was admitted by.
    pub at: Option<u32>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(note) = &self.holder_note {
            let _ = std::fs::remove_file(note);
        }
    }
}

fn slot_paths(dir: &Path, slot: u32) -> (PathBuf, PathBuf) {
    (dir.join(format!("heavy-{slot}.lock")), dir.join(format!("heavy-{slot}.holder")))
}

pub(super) fn try_hold(file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn try_share(file: &File) -> Result<bool> {
    match file.try_lock_shared() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// The admission lock, held only while a run is admitted (or `status` looks): counting the slots held and taking one
/// is then one step for every stagehand. (An older stagehand that does not take it can still take a slot between the
/// two; then the count is one short until it ends.) It is tried for up to `within`, and given up on at once when the
/// lab is interrupted, so a stagehand stopped while holding it (Ctrl-Z) holds no one else up for long: `None` then.
pub(super) fn admission(dir: &Path, within: std::time::Duration) -> Result<Option<File>> {
    let path = dir.join("admission.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let until = std::time::Instant::now() + within;
    loop {
        if try_hold(&file).with_context(|| format!("lock {}", path.display()))? {
            return Ok(Some(file));
        }
        if super::guard::interrupted() || std::time::Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// How long a run tries the admission lock each time before it counts as busy, and `status` before it gives up.
const ADMISSION_TRY: std::time::Duration = std::time::Duration::from_secs(2);
const ADMISSION_LOOK: std::time::Duration = std::time::Duration::from_secs(5);

/// The slot numbers to look at: `0..slots`, and every slot file already in the folder (a slot a window of the
/// schedule opened, or another configuration did, may still be held).
fn slot_numbers(dir: &Path, slots: u32) -> Vec<u32> {
    let mut numbers: Vec<u32> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_prefix("heavy-")?.strip_suffix(".lock")?.parse().ok())
        .collect();
    numbers.extend(0..slots);
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

/// Whether a run holds the slot file `lock` now (tried, and given back at once). Only a file that is not there is
/// free for want of one; one that cannot be opened is an error, never taken for free.
fn held_now(lock: &Path) -> Result<bool> {
    match File::open(lock) {
        Ok(file) => {
            if try_hold(&file).with_context(|| format!("lock {}", lock.display()))? {
                let _ = file.unlock();
                Ok(false)
            } else {
                Ok(true)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("open {}", lock.display())),
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn read_holder(path: &Path) -> Option<Holder> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Take the extra lock files (shared) and one heavy slot, while fewer slots are held than `config` allows at this
/// minute (read once the admission lock is held, so a window opening or closing meanwhile is seen), or nothing and
/// what was busy. The run is held to the limits of that minute ([`Held::at`]).
pub fn try_take(config: &Config, command: &str) -> Result<std::result::Result<Held, Busy>> {
    let dir = run_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let Some(_admission) = admission(&dir, ADMISSION_TRY)? else { return Ok(Err(Busy::Admission)) };
    let at = super::config::minute_now();
    let now = config.at_minute(at);
    let locks = &now.locks;
    let mut files = Vec::new();
    let mut missing = Vec::new();
    let mut extra = locks.extra.clone();
    extra.sort();
    extra.dedup();
    for path in extra {
        // Opened as it is (never created): it belongs to another tool.
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(path);
                continue;
            }
            Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
        };
        if !try_share(&file).with_context(|| format!("lock {}", path.display()))? {
            return Ok(Err(Busy::Extra(path)));
        }
        files.push(file);
    }
    let mut holders = Vec::new();
    for slot in slot_numbers(&dir, locks.heavy_slots) {
        let (lock, note) = slot_paths(&dir, slot);
        if held_now(&lock)? {
            holders.push(read_holder(&note));
        }
    }
    if holders.len() >= locks.heavy_slots as usize {
        return Ok(Err(Busy::Slots(holders)));
    }
    holders.clear();
    for slot in 0..locks.heavy_slots {
        let (lock, note) = slot_paths(&dir, slot);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock)
            .with_context(|| format!("open {}", lock.display()))?;
        if try_hold(&file).with_context(|| format!("lock {}", lock.display()))? {
            let holder = Holder {
                pid: std::process::id(),
                command: command.to_string(),
                cwd: std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
                started_unix: now_unix(),
            };
            std::fs::write(&note, serde_json::to_string(&holder)? + "\n")
                .with_context(|| format!("write {}", note.display()))?;
            files.push(file);
            return Ok(Ok(Held { _files: files, holder_note: Some(note), missing, at }));
        }
        holders.push(read_holder(&note));
    }
    Ok(Err(Busy::Slots(holders)))
}

/// What each part of the lock is doing now, for `stagehand status`.
pub struct State {
    /// Each slot up to `heavy_slots`, and any other one held now: `None` free, `Some(holder note)` held.
    pub slots: Vec<(u32, Option<Option<Holder>>)>,
    pub extra: Vec<(PathBuf, &'static str)>,
}

impl State {
    /// How many slots are held now.
    pub fn held(&self) -> usize {
        self.slots.iter().filter(|(_, h)| h.is_some()).count()
    }
}

pub fn state(locks: &Locks) -> Result<State> {
    let dir = run_dir();
    let _admission = if dir.is_dir() {
        let held = admission(&dir, ADMISSION_LOOK)?;
        anyhow::ensure!(held.is_some(), "{}", Busy::Admission);
        held
    } else {
        None
    };
    let mut slots = Vec::new();
    for slot in slot_numbers(&dir, locks.heavy_slots) {
        let (lock, note) = slot_paths(&dir, slot);
        let held = held_now(&lock)?.then(|| read_holder(&note));
        if held.is_some() || slot < locks.heavy_slots {
            slots.push((slot, held));
        }
    }
    let mut extra = Vec::new();
    for path in &locks.extra {
        let what = match File::open(path) {
            Ok(file) => {
                if try_hold(&file)? {
                    let _ = file.unlock();
                    "free"
                } else if try_share(&file)? {
                    let _ = file.unlock();
                    "shared by stagehand runs"
                } else {
                    "held by another tool"
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "missing",
            Err(_) => "unreadable",
        };
        extra.push((path.clone(), what));
    }
    Ok(State { slots, extra })
}
