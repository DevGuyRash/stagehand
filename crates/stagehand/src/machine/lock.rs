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
    /// Another stagehand (`holder`, as its note says) holds the admission lock, and has for longer than a moment.
    Admission { holder: Option<u32> },
    /// Another real game session is still starting.
    Starting,
    /// The run's wait ran out before it was let in.
    Late,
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
            Busy::Admission { holder } => match holder {
                Some(pid) => write!(
                    f,
                    "pid {pid} holds the admission lock (stopped mid-admission? `kill -CONT {pid}` or end it)"
                ),
                None => f.write_str("another stagehand holds the admission lock (one stopped mid-admission?)"),
            },
            Busy::Starting => f.write_str("another game session is still starting"),
            Busy::Late => f.write_str("its wait ran out"),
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
    // This file is never unlinked. Its OS lock, not its presence or a pid file, is the startup permit.
    boot: Option<File>,
    holder_note: PathBuf,
    /// The minute of the day the run was let in at, where the local time could be told: its limits are that minute's.
    pub at: Option<u32>,
}

impl Held {
    /// Only boot has finished. The heavy slot and its memory watchdog still belong to this session.
    pub(crate) fn finish_boot(&mut self) {
        self.boot = None;
    }
}

const BOOT_FILE: &str = "session-boot.lock";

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

/// The admission lock, held only for one step (a run's try, a look, a pause: milliseconds), with the holder's pid in a
/// note beside it. It is tried for up to `within`, and given up on at once when the lab is interrupted: `None` then.
/// A stagehand stopped while it holds it (Ctrl-Z) holds every other up until it is continued or ended, which the
/// others then say, naming it.
fn admission(dir: &Path, within: Duration) -> Result<Option<Admission>> {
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
            let note = dir.join("admission.holder");
            let _ = std::fs::write(&note, format!("{}\n", std::process::id()));
            return Ok(Some(Admission { note, _file: file }));
        }
        if super::guard::interrupted() || Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The admission lock, held; its holder's note goes with it (before the lock is let go), so a note never names a
/// holder that has let go.
struct Admission {
    note: PathBuf,
    _file: File,
}

impl Drop for Admission {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.note);
    }
}

/// Who holds the admission lock, as its note says.
fn admission_holder(dir: &Path) -> Option<u32> {
    std::fs::read_to_string(dir.join("admission.holder")).ok()?.trim().parse().ok()
}

fn admission_or_error(dir: &Path) -> Result<Admission> {
    admission(dir, ADMISSION_LOOK)?
        .ok_or_else(|| anyhow::anyhow!("{}", Busy::Admission { holder: admission_holder(dir) }))
}

/// The slot numbers to look at: `0..slots`, and every slot file already in the folder (a slot a window of the
/// schedule opened, or another configuration did, may still be held).
fn slot_numbers(dir: &Path, slots: u32) -> Result<Vec<u32>> {
    let mut numbers = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let name = entry.with_context(|| format!("read {}", dir.display()))?.file_name();
        if let Some(n) = name.to_str().and_then(|n| n.strip_prefix("heavy-")?.strip_suffix(".lock")?.parse().ok()) {
            numbers.push(n);
        }
    }
    numbers.extend(0..slots);
    numbers.sort_unstable();
    numbers.dedup();
    Ok(numbers)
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
    for slot in slot_numbers(dir, slots)? {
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

/// The memory `w` needs available to start under `config` at `minute`: its gate, with its own profile and need.
fn gate_of(config: &Config, minute: Option<u32>, w: &Waiter) -> f64 {
    let limits = Config { chosen: w.profile.clone(), ..config.clone() }.at_minute(minute);
    start_gate(limits.memory.start_above_gib, limits.memory.stop_below_gib, w.need_gib)
}

/// What the lock holds at one moment, under the admission lock: what admission decides from, and `status` shows.
struct Moment {
    at: Option<u32>,
    now: Config,
    counters: Counters,
    paused: Vec<Paused>,
    line: Line,
    slots: Slots,
    booting: bool,
    available: f64,
    now_unix: u64,
}

impl Moment {
    fn read(dir: &Path, config: &Config, live: Vec<Waiter>, probe: &mut Probe) -> Result<Moment> {
        let at = super::config::minute_now();
        let now = config.at_minute(at);
        let counters = Counters::read(dir);
        let paused = queue::paused(dir)?;
        let line = queue::line_of(live, &counters, &paused);
        let slots = slots_now(dir, now.locks.heavy_slots)?;
        Ok(Moment {
            at,
            now,
            counters,
            paused,
            line,
            slots,
            booting: held_now(&dir.join(BOOT_FILE))?,
            available: probe.available_gib(),
            now_unix: queue::now_unix(),
        })
    }

    fn held(&self) -> Vec<Option<Holder>> {
        self.slots.iter().filter_map(|(_, h)| h.clone()).collect()
    }

    /// Whether `me` (in the line, or a run of its project about to join) would be let in now, under `config`; `None`
    /// if so, else what holds it back.
    fn decide(&self, config: &Config, me: &Waiter) -> Option<(Blocked, Busy)> {
        let slots = self.now.locks.heavy_slots;
        let held = self.held();
        let free = (slots as usize).saturating_sub(held.len());
        let gate = gate_of(config, self.at, me);
        if let Some(p) = self.paused.iter().find(|p| p.project.id == me.project.id) {
            return Some((Blocked::Paused, Busy::Paused(p.project.name.clone())));
        }
        if free == 0 {
            return Some((Blocked::Slots, Busy::Slots { held, of: slots }));
        }
        if me.session_boot && self.booting {
            return Some((Blocked::Starting, Busy::Starting));
        }
        let mut line = self.line.clone();
        if !line.waiting.iter().any(|w| w.seq == me.seq) {
            line.waiting.push(me.clone());
        }
        let order = line.eligible_for_boot(
            &self.counters.served,
            |w| gate_of(config, self.at, w),
            self.available,
            self.now_unix,
            Some(me.seq),
            Some(!self.booting),
        );
        if me.session_boot && !order.iter().any(|w| w.seq == me.seq) {
            // One exact boot turn, even when several heavy slots are free. A quicker poll cannot jump ahead.
            let next = order.iter().find(|w| w.session_boot).expect("the earlier boot in turn");
            return Some((Blocked::Line, Busy::Line { ahead: 1, next: Box::new(next.clone()) }));
        }
        let ahead: Vec<&Waiter> = order.iter().take_while(|w| w.seq != me.seq).collect();
        if ahead.len() >= free {
            return Some((Blocked::Line, Busy::Line { ahead: ahead.len(), next: Box::new(ahead[0].clone()) }));
        }
        if self.available <= gate {
            let (start, stop) = (self.now.memory.start_above_gib, self.now.memory.stop_below_gib);
            return Some((
                Blocked::Memory,
                Busy::Memory { available: self.available, gate, start, stop, need: me.need_gib },
            ));
        }
        None
    }
}

/// One try at letting a heavy run in, in one step under the admission lock (tried for up to `within`). With no
/// `ticket`, the run takes its place in line first; a ticket that has gone from the line (its files removed) is
/// replaced. A run whose wait runs out at `until` is never let in after it. On success the run holds a slot, its turn is
/// counted and it leaves the line; else the ticket says what held it back.
#[allow(clippy::too_many_arguments)]
pub fn try_admit(
    config: &Config,
    label: &str,
    need_gib: f64,
    within: Duration,
    until: Option<Instant>,
    ticket: &mut Option<Ticket>,
    probe: &mut Probe,
) -> Result<std::result::Result<Held, Busy>> {
    try_admit_launch(config, super::Launch::Job(label), need_gib, within, until, ticket, probe)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_admit_launch(
    config: &Config,
    launch: super::Launch<'_>,
    need_gib: f64,
    within: Duration,
    until: Option<Instant>,
    ticket: &mut Option<Ticket>,
    probe: &mut Probe,
) -> Result<std::result::Result<Held, Busy>> {
    let dir = run_dir();
    let Some(_admission) = admission(&dir, within)? else {
        return Ok(Err(Busy::Admission { holder: admission_holder(&dir) }));
    };
    let mut counters = Counters::read(&dir);
    let mut live = queue::scan(&dir)?;
    if ticket.as_ref().is_none_or(|t| !live.iter().any(|w| w.seq == t.waiter.seq)) {
        *ticket = None;
        let joined = queue::join(&dir, &mut counters, &live, launch, config.chosen.clone(), need_gib)?;
        live.push(joined.waiter.clone());
        *ticket = Some(joined);
    }
    let me = ticket.as_mut().expect("a ticket just taken");
    let moment = Moment::read(&dir, config, live, probe)?;
    let gate = gate_of(config, moment.at, &me.waiter);
    if let Some((blocked, busy)) = moment.decide(config, &me.waiter) {
        me.tried(gate, blocked)?;
        return Ok(Err(busy));
    }
    if until.is_some_and(|t| Instant::now() >= t) {
        return Ok(Err(Busy::Late));
    }
    // Both lock acquisitions happen inside this one short admission transaction; no run waits while holding it.
    // If booking the slot fails, the local file closes too. Never hold the global admission lock across a JVM boot.
    let boot = if me.waiter.session_boot {
        let path = dir.join(BOOT_FILE);
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        if !try_hold(&file).with_context(|| format!("lock {}", path.display()))? {
            me.tried(gate, Blocked::Starting)?;
            return Ok(Err(Busy::Starting));
        }
        Some(file)
    } else {
        None
    };
    let slots = moment.now.locks.heavy_slots;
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
            let mine = me.waiter.seq;
            let waiting: Vec<Waiter> =
                moment.line.waiting.iter().chain(&moment.line.passed_over).filter(|w| w.seq != mine).cloned().collect();
            counters.serve(&me.waiter.project.id, &waiting);
            counters.write(&dir)?;
            *ticket = None;
            return Ok(Ok(Held { _slot: file, boot, holder_note: note, at: moment.at }));
        }
    }
    // Counted free, yet none could be taken: a slot held by something that never counted.
    me.tried(gate, Blocked::Slots)?;
    Ok(Err(Busy::Slots { held: moment.held(), of: slots }))
}

/// One waiter as `status` shows it: its gate now, and whether it could start now.
pub struct Shown {
    pub waiter: Waiter,
    pub gate_gib: f64,
    pub could_start: bool,
    pub waits_for_boot: bool,
}

/// What the lock is doing, as one look under the admission lock: for `status`.
pub struct Look {
    pub at: Option<u32>,
    /// The limits in force at that moment.
    pub now: Config,
    pub slots: Vec<(u32, Option<Option<Holder>>)>,
    pub session_booting: bool,
    /// The line in turn, and the paused projects' runs apart.
    pub waiting: Vec<Shown>,
    pub passed_over: Vec<Waiter>,
    pub paused: Vec<Paused>,
    pub available_gib: f64,
    pub now_unix: u64,
    /// Whether a heavy run of the looking folder's project would be let in now, and if not why: the very decision
    /// admission would make.
    pub verdict: String,
}

impl Look {
    pub fn held(&self) -> usize {
        self.slots.iter().filter(|(_, h)| h.is_some()).count()
    }
}

pub fn look(config: &Config) -> Result<Look> {
    let dir = run_dir();
    let _admission = admission_or_error(&dir)?;
    let moment = Moment::read(&dir, config, queue::scan(&dir)?, &mut Probe::new())?;
    // A run of this folder's project, as it would join now.
    let newcomer = Waiter {
        seq: u64::MAX,
        pid: std::process::id(),
        program: String::new(),
        project: queue::this_project(),
        joined_turn: moment.counters.turn,
        since_unix: moment.now_unix,
        profile: config.chosen.clone(),
        need_gib: 0.0,
        session_boot: false,
        tried_unix: moment.now_unix,
        wants_gib: 0.0,
        blocked: Blocked::Line,
    };
    let verdict = match moment.decide(config, &newcomer) {
        None => "could start".to_string(),
        Some((_, busy)) => format!("would wait ({busy})"),
    };
    // In the order slots would go: those that could start now, as admission would serve them, then the rest in turn.
    let first = moment.line.eligible_for_boot(
        &moment.counters.served,
        |w| gate_of(config, moment.at, w),
        moment.available,
        moment.now_unix,
        None,
        Some(!moment.booting),
    );
    let rest = moment.line.waiting.iter().filter(|w| !first.iter().any(|f| f.seq == w.seq));
    let waiting = first
        .iter()
        .chain(rest)
        .map(|w| {
            let gate_gib = gate_of(config, moment.at, w);
            let ready = w.could_start(gate_gib, moment.available, moment.now_unix);
            let waits_for_boot = w.session_boot && ready && !first.iter().any(|f| f.seq == w.seq);
            Shown { waiter: w.clone(), gate_gib, could_start: ready && !waits_for_boot, waits_for_boot }
        })
        .collect();
    Ok(Look {
        at: moment.at,
        now: moment.now.clone(),
        slots: moment.slots.clone(),
        session_booting: moment.booting,
        waiting,
        passed_over: moment.line.passed_over.clone(),
        paused: moment.paused.clone(),
        available_gib: moment.available,
        now_unix: moment.now_unix,
        verdict,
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

/// A slot a session has said it is giving up: held (locked) by that session until it ends, so it is counted as free
/// already, and two idle sessions never both give theirs up for one waiter.
pub struct Releasing {
    path: PathBuf,
    _lock: File,
}

impl Drop for Releasing {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// How many slots sessions are giving up now.
fn releasing_now(dir: &Path) -> Result<usize> {
    let mut n = 0;
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("releasing-") && n.ends_with(".lock"))
        {
            let Ok(file) = File::open(&path) else { continue };
            if try_hold(&file)? {
                let _ = std::fs::remove_file(&path);
                let _ = file.unlock();
            } else {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// For a session of `project` with nothing to do, freeing `freed_gib` of memory when it ends: the waiter its slot
/// would go to, and the note that it is being given up, if giving it up makes a slot free (every slot is held, and none
/// is being given up already) and the first waiter in turn that could start then is another project's. `None` too
/// while the admission lock is busy: an idle session is never stopped on a guess.
pub fn wanted_by_another(config: &Config, project: &Project, freed_gib: f64) -> Result<Option<(Waiter, Releasing)>> {
    wanted_by_another_in(&run_dir(), config, project, freed_gib)
}

fn wanted_by_another_in(
    dir: &Path,
    config: &Config,
    project: &Project,
    freed_gib: f64,
) -> Result<Option<(Waiter, Releasing)>> {
    let dir = dir.to_path_buf();
    let Some(_admission) = admission(&dir, ADMISSION_TRY)? else { return Ok(None) };
    // The slots being given up are counted before the slots held: a session lets its slot go before its note, so a
    // session that ends between the two counts is never counted as holding a slot it is no longer giving up.
    let giving = releasing_now(&dir)?;
    let mut moment = Moment::read(&dir, config, queue::scan(&dir)?, &mut Probe::new())?;
    let held = moment.held().len();
    if held.saturating_sub(giving) != moment.now.locks.heavy_slots as usize {
        return Ok(None);
    }
    moment.available += freed_gib;
    let order = moment.line.eligible_for_boot(
        &moment.counters.served,
        |w| gate_of(config, moment.at, w),
        moment.available,
        moment.now_unix,
        None,
        Some(!moment.booting),
    );
    let Some(next) = order.into_iter().next().filter(|w| w.project.id != project.id) else { return Ok(None) };
    let path = dir.join(format!("releasing-{}.lock", std::process::id()));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    anyhow::ensure!(try_hold(&lock)?, "{} is held by another process", path.display());
    Ok(Some((next, Releasing { path, _lock: lock })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Limits any run can start under, whatever the machine's memory.
    fn open_config(slots: u32) -> Config {
        let mut c = Config::default();
        c.memory.start_above_gib = 0.1;
        c.memory.stop_below_gib = 0.1;
        c.memory.kill_below_gib = 0.1;
        c.locks.heavy_slots = slots;
        c
    }

    fn hold_slot(dir: &Path, slot: u32) -> File {
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(slot_paths(dir, slot).0).unwrap();
        assert!(try_hold(&file).unwrap());
        file
    }

    #[test]
    fn an_idle_ready_session_keeps_its_slot_for_a_waiter_that_cannot_boot_yet() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let config = open_config(2);
        let idle_project = Project { id: "already-ready".into(), name: "already-ready".into() };
        let (_idle, _starting) = (hold_slot(dir, 0), hold_slot(dir, 1));
        let permit = File::options().write(true).create_new(true).open(dir.join(BOOT_FILE)).unwrap();
        assert!(try_hold(&permit).unwrap());
        let mut counters = Counters::default();
        let _queued = queue::join(dir, &mut counters, &[], super::super::Launch::Session, None, 0.0).unwrap();
        assert!(wanted_by_another_in(dir, &config, &idle_project, 0.0).unwrap().is_none());
        drop(permit);
        assert!(wanted_by_another_in(dir, &config, &idle_project, 0.0).unwrap().is_some());
    }

    #[test]
    fn an_idle_session_gives_up_its_slot_only_when_that_frees_one_for_another_project() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let session = Project { id: "idle-session".into(), name: "idle-session".into() };
        let config = open_config(1);
        let _held = hold_slot(dir, 0);
        // Nobody waiting: nothing to give up for.
        assert!(wanted_by_another_in(dir, &config, &session, 0.0).unwrap().is_none());
        // A run of another project (this test's own) waits: the slot is given up, and said to be.
        let mut counters = Counters::default();
        let _ticket = queue::join(dir, &mut counters, &[], super::super::Launch::Job("probe"), None, 0.0).unwrap();
        let (next, releasing) = wanted_by_another_in(dir, &config, &session, 0.0).unwrap().expect("given up");
        assert_eq!(next.program, "probe");
        // A second idle session does not give its slot up for the same waiter while the first is giving its up.
        let _second = hold_slot(dir, 1);
        let two = open_config(2);
        assert!(wanted_by_another_in(dir, &two, &session, 0.0).unwrap().is_none());
        drop(releasing);
        assert!(wanted_by_another_in(dir, &two, &session, 0.0).unwrap().is_some());
        // A slot already free: nothing to give up.
        drop(_second);
        assert!(wanted_by_another_in(dir, &two, &session, 0.0).unwrap().is_none());
        // The next run in turn is the session's own project's: its slot stays.
        let own = queue::this_project();
        assert!(wanted_by_another_in(dir, &config, &own, 0.0).unwrap().is_none());
    }
}
