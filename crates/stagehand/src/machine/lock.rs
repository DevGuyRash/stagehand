//! The machine-wide lock every project's lab shares: heavy slots, taken in turn from a line.
//!
//! Locks are the operating system's own (`flock` on Unix, `LockFileEx` on Windows), so a holder that dies releases
//! them and no stale lock is ever left. A heavy run is let in by one step under a short admission lock: it takes a place
//! in line if it has none, and takes a slot only while its project is not paused, fewer slots are held than the limits
//! of that minute allow (counting every slot file, so a run keeps counting in a slot a closed window opened), no run
//! ahead of it in turn that could start now would take the slot first, and memory is above its gate. Every stagehand
//! on a machine must be one that speaks this: an older one knows no line.

use super::config::Config;
use super::memory::Probe;
use super::queue::{self, Blocked, Counters, Line, Paused, Project, Ticket, Waiter};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
    /// The program it runs (its name only).
    pub program: String,
    pub project: String,
    pub started_unix: u64,
}

/// What kept a run from being let in.
#[derive(Debug, Clone)]
pub enum Busy {
    /// Every heavy slot is held (by these, as far as their notes say).
    Slots { held: Vec<Option<Holder>>, of: u32 },
    /// Another stagehand holds the admission lock, and has for longer than a moment.
    Admission,
    /// Runs ahead of it in turn could start (the first of them named).
    Line { ahead: usize, next: Box<Waiter> },
    /// Its project is paused.
    Paused(String),
    /// Too little memory: `gate` is what it starts above.
    Memory { available: f64, gate: f64, start: f64, stop: f64, need: f64 },
}

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Busy::Slots { held, of } => {
                let who: Vec<String> = held
                    .iter()
                    .map(|h| match h {
                        Some(h) => format!("pid {} ({}) of {}", h.pid, h.program, h.project),
                        None => "another run".into(),
                    })
                    .collect();
                write!(f, "every heavy slot is held ({} of {of}): {}", held.len(), who.join("; "))
            }
            Busy::Admission => f.write_str("another stagehand holds the admission lock (one stopped mid-admission?)"),
            Busy::Line { ahead, next } => write!(
                f,
                "{ahead} {} ahead in line could start first, next pid {} ({}) of {}",
                if *ahead == 1 { "run" } else { "runs" },
                next.pid,
                next.program,
                next.project.name
            ),
            Busy::Paused(project) => write!(f, "{project} is paused (`stagehand resume` lets its runs go)"),
            Busy::Memory { available, gate, start, stop, need } => {
                if gate > start {
                    write!(
                        f,
                        "memory: {available:.1} GiB available; this run needs {need:.1} GiB above the stop line at \
                         {stop}, so it starts above {gate:.1}"
                    )
                } else {
                    write!(f, "memory: {available:.1} GiB available, a heavy run starts above {start}")
                }
            }
        }
    }
}

/// The slot a run was let into; dropping it gives the slot back.
pub struct Held {
    _slot: File,
    holder_note: PathBuf,
    /// The minute of the day the run was let in at, where the local time could be told: its limits are that minute's.
    pub at: Option<u32>,
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.holder_note);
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

/// How long a run tries the admission lock at each try before it counts as busy, and a look or a change (`status`,
/// `pause`) before it gives up.
const ADMISSION_TRY: Duration = Duration::from_secs(2);
const ADMISSION_LOOK: Duration = Duration::from_secs(5);

/// The admission lock, held only for one step: a run's try, a look, a pause. It is tried for up to `within`, and given
/// up on at once when the lab is interrupted, so a stagehand stopped while holding it (Ctrl-Z) holds no one up for
/// long: `None` then. (A stagehand stopped while holding it holds every other up until it is continued or killed.)
fn admission(dir: &Path, within: Duration) -> Result<Option<File>> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join("admission.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let until = Instant::now() + within;
    loop {
        if try_hold(&file).with_context(|| format!("lock {}", path.display()))? {
            return Ok(Some(file));
        }
        if super::guard::interrupted() || Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn admission_or_error(dir: &Path) -> Result<File> {
    admission(dir, ADMISSION_LOOK)?.ok_or_else(|| anyhow::anyhow!("{}", Busy::Admission))
}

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

fn read_holder(path: &Path) -> Option<Holder> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Each slot up to `slots`, and any other one held now: `None` free, `Some(note)` held.
type Slots = Vec<(u32, Option<Option<Holder>>)>;

fn slots_now(dir: &Path, slots: u32) -> Result<Slots> {
    let mut all = Vec::new();
    for slot in slot_numbers(dir, slots) {
        let (lock, note) = slot_paths(dir, slot);
        let held = held_now(&lock)?.then(|| read_holder(&note));
        if held.is_some() || slot < slots {
            all.push((slot, held));
        }
    }
    Ok(all)
}

/// The memory a heavy run starts above: the start line, or, for a run that will take `need_gib` itself, that much
/// above the stop line where that is more.
pub(super) fn start_gate(start_above_gib: f64, stop_below_gib: f64, need_gib: f64) -> f64 {
    start_above_gib.max(stop_below_gib + need_gib)
}

/// One try at letting a heavy run in, in one step under the admission lock (tried for up to `within`). With no
/// `ticket`, the run takes its place in line first; a ticket that has gone from the line (its files removed) is
/// replaced. On success the run holds a slot, its turn is counted and it leaves the line; else the ticket says what held
/// it back, so the waiters behind it can tell whether it stands in their way.
pub fn try_admit(
    config: &Config,
    command: &str,
    need_gib: f64,
    within: Duration,
    ticket: &mut Option<Ticket>,
    probe: &mut Probe,
) -> Result<std::result::Result<Held, Busy>> {
    let dir = run_dir();
    let Some(_admission) = admission(&dir, within)? else { return Ok(Err(Busy::Admission)) };
    let mut counters = Counters::read(&dir);
    let live = queue::scan(&dir)?;
    if ticket.as_ref().is_none_or(|t| !live.iter().any(|w| w.seq == t.waiter.seq)) {
        *ticket = None;
        *ticket = Some(queue::join(&dir, &mut counters, &live, command)?);
    }
    let me = ticket.as_mut().expect("a ticket just taken");
    let mut live = live;
    live.retain(|w| w.seq != me.waiter.seq);
    live.push(me.waiter.clone());
    let paused = queue::paused(&dir)?;
    let line = queue::line_of(live, &counters, &paused);
    let at = super::config::minute_now();
    let now = config.at_minute(at);
    let (start, stop, slots) = (now.memory.start_above_gib, now.memory.stop_below_gib, now.locks.heavy_slots);
    let gate = start_gate(start, stop, need_gib);
    let available = probe.available_gib();
    let held: Vec<Option<Holder>> = slots_now(&dir, slots)?.into_iter().filter_map(|(_, h)| h).collect();
    let free = (slots as usize).saturating_sub(held.len());
    let in_the_way = line.in_the_way(me.waiter.seq, available, queue::now_unix());
    let busy = if paused.iter().any(|p| p.project.id == me.waiter.project.id) {
        Some((Blocked::Paused, Busy::Paused(me.waiter.project.name.clone())))
    } else if free == 0 {
        Some((Blocked::Slots, Busy::Slots { held, of: slots }))
    } else if in_the_way.len() >= free {
        Some((Blocked::Line, Busy::Line { ahead: in_the_way.len(), next: Box::new(in_the_way[0].clone()) }))
    } else if available <= gate {
        Some((Blocked::Memory, Busy::Memory { available, gate, start, stop, need: need_gib }))
    } else {
        None
    };
    if let Some((blocked, busy)) = busy {
        me.tried(gate, blocked)?;
        return Ok(Err(busy));
    }
    for slot in 0..slots {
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
                program: me.waiter.program.clone(),
                project: me.waiter.project.name.clone(),
                started_unix: queue::now_unix(),
            };
            std::fs::write(&note, serde_json::to_string(&holder)? + "\n")
                .with_context(|| format!("write {}", note.display()))?;
            counters.serve(&me.waiter.project.id);
            counters.write(&dir)?;
            *ticket = None;
            return Ok(Ok(Held { _slot: file, holder_note: note, at }));
        }
    }
    // Counted free, yet none could be taken: a slot held by something that never counted.
    me.tried(gate, Blocked::Slots)?;
    Ok(Err(Busy::Slots { held: slots_now(&dir, slots)?.into_iter().filter_map(|(_, h)| h).collect(), of: slots }))
}

/// What the lock is doing, as one look under the admission lock: for `status`.
pub struct Look {
    pub at: Option<u32>,
    pub heavy_slots: u32,
    pub slots: Vec<(u32, Option<Option<Holder>>)>,
    pub line: Line,
    pub paused: Vec<Paused>,
    pub available_gib: f64,
    pub now_unix: u64,
}

impl Look {
    pub fn held(&self) -> usize {
        self.slots.iter().filter(|(_, h)| h.is_some()).count()
    }

    /// Whether a heavy run of `project` started now would be let in, and if not why, under limits whose start line is
    /// `start_above_gib`.
    pub fn verdict(&self, project: &Project, start_above_gib: f64) -> String {
        let free = (self.heavy_slots as usize).saturating_sub(self.held());
        let ahead = self.line.waiting.iter().filter(|w| w.could_start(self.available_gib, self.now_unix)).count();
        if let Some(p) = self.paused.iter().find(|p| p.project.id == project.id) {
            format!("would wait ({} is paused)", p.project.name)
        } else if free == 0 {
            format!("would wait (every heavy slot is held: {} of {})", self.held(), self.heavy_slots)
        } else if ahead >= free {
            format!("would wait ({ahead} in line could start first)")
        } else if self.available_gib <= start_above_gib {
            format!("would wait ({:.1} GiB is not above {start_above_gib})", self.available_gib)
        } else {
            "could start".into()
        }
    }
}

pub fn look(config: &Config) -> Result<Look> {
    let dir = run_dir();
    let _admission = admission_or_error(&dir)?;
    let at = super::config::minute_now();
    let now = config.at_minute(at);
    let counters = Counters::read(&dir);
    let paused = queue::paused(&dir)?;
    let line = queue::line_of(queue::scan(&dir)?, &counters, &paused);
    Ok(Look {
        at,
        heavy_slots: now.locks.heavy_slots,
        slots: slots_now(&dir, now.locks.heavy_slots)?,
        line,
        paused,
        available_gib: Probe::new().available_gib(),
        now_unix: queue::now_unix(),
    })
}

/// Pause `project`: its waiting runs keep their place but are passed over, and its new heavy runs wait, until it is
/// resumed. Its running runs go on.
pub fn pause(project: &Project) -> Result<()> {
    let dir = run_dir();
    let _admission = admission_or_error(&dir)?;
    queue::pause_held(&dir, project)
}

/// Resume `project`; whether it was paused.
pub fn resume(project: &Project) -> Result<bool> {
    let dir = run_dir();
    let _admission = admission_or_error(&dir)?;
    queue::resume_held(&dir, project)
}

/// For a session of `project` with nothing to do: the waiter its slot would go to, if every slot is held (under
/// `config` now) and the first waiter in turn that still tries is of another project. `None` too while the admission
/// lock is busy: an idle session is never stopped on a guess.
pub fn wanted_by_another(config: &Config, project: &Project) -> Result<Option<Waiter>> {
    let dir = run_dir();
    let Some(_admission) = admission(&dir, ADMISSION_TRY)? else { return Ok(None) };
    let now = config.now();
    let slots = slots_now(&dir, now.locks.heavy_slots)?;
    let held = slots.iter().filter(|(_, h)| h.is_some()).count();
    if held < now.locks.heavy_slots as usize {
        return Ok(None);
    }
    let counters = Counters::read(&dir);
    let line = queue::line_of(queue::scan(&dir)?, &counters, &queue::paused(&dir)?);
    Ok(line.next_fresh(queue::now_unix()).filter(|w| w.project.id != project.id).cloned())
}
