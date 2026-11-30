//! The machine-wide lock every project's lab shares: heavy slots, plus other tools' lock files.
//!
//! Locks are the operating system's own (`flock` on Unix, `LockFileEx` on Windows), so a holder that dies releases
//! them and no stale lock is ever left. Everything is taken with `try_lock` and given back at once if any part is
//! busy, so two labs can never hold one part each and wait for the other.

use super::config::Locks;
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
        }
    }
}

/// The parts of the lock a run holds; dropping it gives them back.
pub struct Held {
    _files: Vec<File>,
    holder_note: Option<PathBuf>,
    /// Extra lock files that did not exist (and so could not be held).
    pub missing: Vec<PathBuf>,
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

fn try_hold(file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn read_holder(path: &Path) -> Option<Holder> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Take the extra lock files and one heavy slot, or nothing and what was busy.
pub fn try_take(locks: &Locks, command: &str) -> Result<std::result::Result<Held, Busy>> {
    let dir = run_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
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
        if !try_hold(&file).with_context(|| format!("lock {}", path.display()))? {
            return Ok(Err(Busy::Extra(path)));
        }
        files.push(file);
    }
    let mut holders = Vec::new();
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
            return Ok(Ok(Held { _files: files, holder_note: Some(note), missing }));
        }
        holders.push(read_holder(&note));
    }
    Ok(Err(Busy::Slots(holders)))
}

/// What each part of the lock is doing now, for `stagehand status`.
pub struct State {
    pub slots: Vec<(u32, Option<Option<Holder>>)>,
    pub extra: Vec<(PathBuf, &'static str)>,
}

pub fn state(locks: &Locks) -> Result<State> {
    let dir = run_dir();
    let mut slots = Vec::new();
    for slot in 0..locks.heavy_slots {
        let (lock, note) = slot_paths(&dir, slot);
        let held = match File::open(&lock) {
            Ok(file) => {
                if try_hold(&file)? {
                    let _ = file.unlock();
                    None
                } else {
                    Some(read_holder(&note))
                }
            }
            Err(_) => None,
        };
        slots.push((slot, held));
    }
    let mut extra = Vec::new();
    for path in &locks.extra {
        let what = match File::open(path) {
            Ok(file) => {
                if try_hold(&file)? {
                    let _ = file.unlock();
                    "free"
                } else {
                    "held"
                }
            }
            Err(_) => "missing",
        };
        extra.push((path.clone(), what));
    }
    Ok(State { slots, extra })
}
