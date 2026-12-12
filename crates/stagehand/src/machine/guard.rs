//! Running a process tree under the machine's limits: its CPUs and priority, a memory cap the kernel holds where the
//! platform lets it, and a watchdog that stops the whole tree when memory runs low, the run outgrows its cap, its
//! deadline passes or the lab is interrupted.

use super::config::{Config, Enforce};
use super::memory::{GIB, Probe};
use anyhow::{Context, Result};
use std::process::{Child, Command, ExitStatus};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The limits a run is held to, read from the user's configuration at the time it starts. Its CPUs, priority, cap and
/// grace stay those of its start; the memory floors it is stopped at follow the schedule while it runs.
#[derive(Debug, Clone)]
pub struct Limits {
    pub start_above_gib: f64,
    pub stop_below_gib: f64,
    pub kill_below_gib: f64,
    pub run_max_gib: Option<f64>,
    pub poll: Duration,
    pub grace: Duration,
    pub cores: Vec<usize>,
    pub nice: i32,
    pub enforce: Enforce,
    /// The configuration these came from, when it has a schedule: the floors are read from it anew as the day goes.
    source: Option<Box<Config>>,
}

impl Limits {
    /// The limits in force now under `config` (its schedule's window of the time, then its chosen profile): for a run
    /// that takes no heavy slot.
    pub fn from_config(config: &Config) -> Result<Limits> {
        Limits::at(config, super::config::minute_now())
    }

    /// The limits of a heavy run `held` admitted: those of the minute it was admitted at.
    pub fn admitted(config: &Config, held: &super::Held) -> Result<Limits> {
        Limits::at(config, held.at)
    }

    /// The limits in force at `minute` of the day under `config` (the machine's own with no minute).
    pub fn at(config: &Config, minute: Option<u32>) -> Result<Limits> {
        let now = config.at_minute(minute);
        let m = &now.memory;
        Ok(Limits {
            start_above_gib: m.start_above_gib,
            stop_below_gib: m.stop_below_gib,
            kill_below_gib: m.kill_below_gib,
            run_max_gib: m.run_max_gib,
            poll: Duration::from_millis(m.poll_ms),
            grace: Duration::from_secs(m.grace_s),
            cores: now.cores()?,
            nice: now.cpu.nice,
            enforce: now.enforce,
            source: (!config.schedule.is_empty()).then(|| Box::new(config.clone())),
        })
    }

    /// The memory floors in force now, `(stop_below_gib, kill_below_gib)`: those of the window of the time where the
    /// configuration has a schedule, the ones read at the start otherwise.
    pub fn floors(&self) -> (f64, f64) {
        match &self.source {
            Some(config) => {
                let now = config.now();
                (now.memory.stop_below_gib, now.memory.kill_below_gib)
            }
            None => (self.stop_below_gib, self.kill_below_gib),
        }
    }
}

/// What the memory guard makes of one reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    Fine,
    /// Below the stop line: stop the run gently.
    Stop {
        below_gib: f64,
    },
    /// Below the kill line: kill the run at once.
    Kill {
        below_gib: f64,
    },
}

/// The memory guard's judgment over a run's life. The lines are those in force at each reading, with two cares for a
/// schedule whose window closes under a run: a kill line that has just risen counts from the next reading on, so the
/// run is first stopped gently rather than killed for memory it already had; and while a run is being stopped gently,
/// it is killed at once only below the kill line in force when its stop began (or a lower one), never for a line that
/// rose since.
#[derive(Debug, Default)]
pub struct MemoryWatch {
    last_kill: Option<f64>,
    effective: Option<f64>,
    stop_kill: Option<f64>,
}

impl MemoryWatch {
    /// A watch for a run held to `limits`: its kill line is the one it was admitted under until a reading says
    /// otherwise, so a window that closes before the first reading is a raised line like any other.
    pub fn new(limits: &Limits) -> MemoryWatch {
        MemoryWatch { last_kill: Some(limits.kill_below_gib), effective: Some(limits.kill_below_gib), stop_kill: None }
    }

    /// Judge `available` GiB under `limits`; `stopping`: whether the run is already being stopped gently (for any
    /// reason). Only `Kill` is said while it is.
    pub fn judge(&mut self, limits: &Limits, available: f64, stopping: bool) -> Verdict {
        self.judge_at(limits.floors(), available, stopping)
    }

    /// [`MemoryWatch::judge`] with the lines in force given, `(stop_below_gib, kill_below_gib)`.
    pub fn judge_at(&mut self, (stop_below, kill_now): (f64, f64), available: f64, stopping: bool) -> Verdict {
        let kill = self.last_kill.map_or(kill_now, |last| last.min(kill_now));
        self.last_kill = Some(kill_now);
        let before = self.effective.replace(kill);
        if stopping {
            // A stop begun for another reason (a cap, a deadline) began under the line of the reading before.
            let kill = kill.min(*self.stop_kill.get_or_insert(before.unwrap_or(kill)));
            return if available < kill { Verdict::Kill { below_gib: kill } } else { Verdict::Fine };
        }
        if available < kill {
            Verdict::Kill { below_gib: kill }
        } else if available < stop_below {
            self.stop_kill = Some(kill);
            Verdict::Stop { below_gib: stop_below }
        } else {
            Verdict::Fine
        }
    }
}

/// Why the guard stopped a run.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    /// Memory fell below `stop_below_gib`: the run was asked to end, then killed after the grace period.
    Low { available_gib: f64, below_gib: f64 },
    /// Memory fell below `kill_below_gib`: the run was killed at once.
    Critical { available_gib: f64, below_gib: f64 },
    /// The run's process tree used more than its cap.
    Cap { used_gib: f64, max_gib: f64 },
    /// The run was still going at its deadline.
    Deadline { after: Duration },
    /// The lab itself was interrupted (Ctrl-C, a terminate signal).
    Interrupted,
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Low { available_gib, below_gib } => {
                write!(f, "memory: {available_gib:.1} GiB available, below {below_gib}")
            }
            Stop::Critical { available_gib, below_gib } => {
                write!(f, "memory: {available_gib:.1} GiB available, below {below_gib}: killed at once")
            }
            Stop::Cap { used_gib, max_gib } => {
                write!(f, "memory cap: the run used {used_gib:.2} GiB, above its {max_gib} GiB")
            }
            Stop::Deadline { after } => write!(f, "deadline: still running after {} s", after.as_secs()),
            Stop::Interrupted => write!(f, "interrupted"),
        }
    }
}

#[derive(Debug)]
pub enum Outcome {
    /// The run ended by itself.
    Exited(ExitStatus),
    /// The guard stopped it.
    Stopped { stop: Stop, status: ExitStatus },
}

/// How firmly the run's memory is capped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enforcement {
    /// A transient systemd scope with this `MemoryMax` (bytes) and no swap: the kernel ends the run beyond it.
    Scope { memory_max: u64 },
    /// A Windows job object: the run's whole tree kept to the lab's CPUs at idle priority, killed with the job when
    /// the run ends or the lab dies, its committed memory capped at `memory_max` (bytes) where a cap is set.
    JobObject { memory_max: Option<u64> },
    /// The watchdog alone.
    Soft,
}

impl std::fmt::Display for Enforcement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Enforcement::Scope { memory_max } => {
                write!(
                    f,
                    "hard: systemd scope (MemoryMax {:.2} GiB, no swap) and the watchdog",
                    *memory_max as f64 / GIB
                )
            }
            Enforcement::JobObject { memory_max: Some(max) } => {
                write!(f, "hard: job object (memory {:.2} GiB) and the watchdog", *max as f64 / GIB)
            }
            Enforcement::JobObject { memory_max: None } => write!(f, "job object (no memory cap) and the watchdog"),
            Enforcement::Soft => write!(f, "soft: the watchdog"),
        }
    }
}

/// The kernel's cap for a run capped at `run_max_gib` by the watchdog: a margin above it (a tenth, at least half a
/// GiB), so the watchdog stops the run gently first and the kernel is the backstop.
pub fn scope_memory_max(run_max_gib: f64) -> u64 {
    ((run_max_gib + (run_max_gib * 0.1).max(0.5)) * GIB) as u64
}

/// Whether this user's systemd can run a capped transient scope (tried once per process).
pub fn systemd_scope_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        cfg!(target_os = "linux")
            && Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--collect", "-p", "MemoryMax=64M", "--", "true"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    })
}

/// `command` made ready to run under `limits`: inside a capped scope where the platform has one, in a process group
/// of its own, kept to the configured CPUs at the configured priority, and (on Linux) ended if the lab dies first.
/// Its standard streams are the caller's to set on the result. (An `env_clear` on `command` is not carried over;
/// its other environment changes and its folder are.)
pub fn prepare(command: &Command, limits: &Limits) -> (Command, Enforcement) {
    let enforcement = match limits.run_max_gib {
        _ if cfg!(windows) && limits.enforce == Enforce::Auto => {
            Enforcement::JobObject { memory_max: limits.run_max_gib.map(scope_memory_max) }
        }
        Some(max) if limits.enforce == Enforce::Auto && systemd_scope_available() => {
            Enforcement::Scope { memory_max: scope_memory_max(max) }
        }
        _ => Enforcement::Soft,
    };
    let mut out = match enforcement {
        Enforcement::Scope { memory_max } => {
            let mut c = Command::new("systemd-run");
            c.args(["--user", "--scope", "--quiet", "--collect", "-p"])
                .arg(format!("MemoryMax={memory_max}"))
                .args(["-p", "MemorySwapMax=0", "--"])
                .arg(command.get_program());
            c
        }
        Enforcement::JobObject { .. } | Enforcement::Soft => Command::new(command.get_program()),
    };
    out.args(command.get_args());
    for (key, value) in command.get_envs() {
        match value {
            Some(v) => out.env(key, v),
            None => out.env_remove(key),
        };
    }
    if let Some(dir) = command.get_current_dir() {
        out.current_dir(dir);
    }
    os::confine(&mut out, limits);
    (out, enforcement)
}

/// Keep `command` to the configured CPUs at the configured priority, in a process group of its own, ended (on Linux)
/// if the lab dies first: what `prepare` does, for a command whose streams or hooks the caller sets itself.
pub fn confine(command: &mut Command, limits: &Limits) {
    os::confine(command, limits);
}

/// Ask the process group that `pid` leads to end, or kill it (`kill`): the way the guard stops a run.
pub fn signal_group(pid: u32, kill: bool) {
    let mut probe = Probe::new();
    let tree: Vec<u32> = probe.tree(pid).into_keys().collect();
    os::signal_tree(pid, &tree, kill, &mut probe);
}

#[cfg(target_os = "linux")]
mod recorded;
#[cfg(target_os = "linux")]
pub(crate) use recorded::stop_groups as stop_recorded_groups;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct ProcessIdentity {
    parent: u32,
    group: u32,
    start: u64,
    live: bool,
}

/// A process's identity and state from a single Linux /proc sample.
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    // The process name inside the parentheses may contain spaces, a closing parenthesis or non-UTF-8 bytes.
    let after_name = stat.iter().rposition(|&b| b == b')')? + 1;
    let mut fields = std::str::from_utf8(&stat[after_name..]).ok()?.split_whitespace();
    let state = fields.next()?; // field 3
    let parent = fields.next()?.parse().ok()?; // field 4
    let group = fields.next()?.parse().ok()?; // field 5
    let start = fields.nth(16)?.parse().ok()?; // field 22
    Some(ProcessIdentity { parent, group, start, live: !matches!(state, "Z" | "X" | "x") })
}

/// When the kernel started `pid` (Linux: field 22 of `/proc/<pid>/stat`): what tells a process apart from a later one
/// given the same number. `None` where there is no such process (or no `/proc`).
pub fn start_time(pid: u32) -> Option<u64> {
    process_identity(pid).map(|process| process.start)
}

/// This exact process is still alive. An exited process can keep its number and start time until its parent reaps it.
pub fn process_is_live(pid: u32, start: u64) -> bool {
    process_identity(pid).is_some_and(|process| process.start == start && process.live)
}

/// The processor time `pid` and the children it waited for have used so far, in clock ticks (Linux: fields 14 to 17
/// of `/proc/<pid>/stat`): what tells a slow process from a stuck one.
pub fn cpu_ticks(pid: u32) -> Option<u64> {
    read_cpu_ticks(pid, 4)
}

/// Only time charged to this process. A waited child's lifetime must not land in one polling interval.
#[cfg(target_os = "linux")]
pub(crate) fn process_cpu_ticks(pid: u32) -> Option<u64> {
    read_cpu_ticks(pid, 2)
}

fn read_cpu_ticks(pid: u32, count: usize) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    // (After the name: state is field 3, so fields 14 to 17 are at 11 to 14.)
    fields.get(11..11 + count)?.iter().map(|v| v.parse::<u64>().ok()).sum()
}

/// End what is left of the process group `pid` led, just after its leader ended: asked to end, then killed.
pub fn end_group(pid: u32) {
    os::reap_group(pid);
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Have Ctrl-C and terminate signals stop the guarded runs gently instead of killing the lab outright (its runs are
/// in process groups of their own, so the terminal's Ctrl-C never reaches them).
pub fn catch_interrupts() {
    os::catch_interrupts();
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// A run under the guard.
pub struct Guarded {
    child: Child,
    pub enforcement: Enforcement,
    limits: Limits,
    probe: Probe,
    /// The run's job object (Windows): closing it, when the run is over, ends whatever of the tree is left.
    #[cfg(windows)]
    _job: Option<os::Job>,
}

impl Guarded {
    /// Start `command` (from `prepare`, its streams set).
    pub fn spawn(mut command: Command, enforcement: Enforcement, limits: &Limits) -> Result<Guarded> {
        let child = command
            .spawn()
            .with_context(|| format!("start {}", crate::display_path(std::path::Path::new(command.get_program()))))?;
        #[cfg(windows)]
        {
            let mut enforcement = enforcement;
            let job = match enforcement {
                Enforcement::JobObject { memory_max } => match os::Job::new(&child, memory_max, limits) {
                    Ok(job) => Some(job),
                    Err(e) => {
                        eprintln!("stagehand: note: no job object ({e}); the watchdog alone holds the limits");
                        enforcement = Enforcement::Soft;
                        None
                    }
                },
                _ => None,
            };
            Ok(Guarded { child, enforcement, limits: limits.clone(), probe: Probe::new(), _job: job })
        }
        #[cfg(not(windows))]
        Ok(Guarded { child, enforcement, limits: limits.clone(), probe: Probe::new() })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// The run's standard output, where it was piped: for a caller that reads it while the run goes on.
    pub fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// Wait for the run to end, stopping it when a limit is crossed. Whatever is left of its process group when it
    /// ends is stopped as well, so no process it started outlives it.
    pub fn watch(mut self, deadline: Option<Duration>) -> Result<Outcome> {
        let started = Instant::now();
        let mut next_probe = started;
        let mut stopping: Option<Stop> = None;
        let mut killed = false;
        let mut kill_at: Option<Instant> = None;
        let mut memory = MemoryWatch::new(&self.limits);
        loop {
            if let Some(status) = self.child.try_wait()? {
                os::reap_group(self.child.id());
                return Ok(match stopping {
                    Some(stop) => Outcome::Stopped { stop, status },
                    None => Outcome::Exited(status),
                });
            }
            let now = Instant::now();
            let mut found: Option<(Stop, bool)> = None;
            if stopping.is_none() {
                if interrupted() {
                    found = Some((Stop::Interrupted, false));
                } else if let Some(d) = deadline
                    && now - started >= d
                {
                    found = Some((Stop::Deadline { after: d }, false));
                }
            }
            if found.is_none() && !killed && now >= next_probe {
                next_probe = now + self.limits.poll;
                let available = self.probe.available_gib();
                match memory.judge(&self.limits, available, stopping.is_some()) {
                    Verdict::Kill { below_gib } => {
                        found = Some((Stop::Critical { available_gib: available, below_gib }, true));
                    }
                    Verdict::Stop { below_gib } => {
                        found = Some((Stop::Low { available_gib: available, below_gib }, false));
                    }
                    Verdict::Fine if stopping.is_none() => {
                        if let Some(max) = self.limits.run_max_gib {
                            let used =
                                self.probe.process_residents([self.child.id()]).values().sum::<u64>() as f64 / GIB;
                            if used > max {
                                found = Some((Stop::Cap { used_gib: used, max_gib: max }, false));
                            }
                        }
                    }
                    Verdict::Fine => {}
                }
            }
            if let Some((stop, at_once)) = found {
                if at_once {
                    self.signal_tree(true);
                    killed = true;
                    kill_at = None;
                } else {
                    self.signal_tree(false);
                    kill_at = Some(now + self.limits.grace);
                }
                stopping = Some(stop);
            } else if kill_at.is_some_and(|t| now >= t) {
                self.signal_tree(true);
                killed = true;
                kill_at = None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn signal_tree(&mut self, kill: bool) {
        let root = self.child.id();
        let tree: Vec<u32> = self.probe.tree(root).into_keys().collect();
        os::signal_tree(root, &tree, kill, &mut self.probe);
    }
}

/// The exit code a shell would report for `status` (128 plus the signal for a process a signal ended).
pub fn exit_code(status: &ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

#[cfg(unix)]
mod os {
    use super::{INTERRUPTED, Limits, Probe};
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    pub fn confine(command: &mut Command, limits: &Limits) {
        command.process_group(0);
        let cores = limits.cores.clone();
        let nice = limits.nice;
        unsafe {
            command.pre_exec(move || {
                #[cfg(target_os = "linux")]
                {
                    // Killed, not asked: with the lab gone, nothing is left to wait out a run that ignores the request.
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let mut set: libc::cpu_set_t = std::mem::zeroed();
                    libc::CPU_ZERO(&mut set);
                    for &c in cores.iter().filter(|&&c| c < libc::CPU_SETSIZE as usize) {
                        libc::CPU_SET(c, &mut set);
                    }
                    if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                #[cfg(not(target_os = "linux"))]
                let _ = &cores;
                if libc::setpriority(libc::PRIO_PROCESS as _, 0, nice) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    pub fn signal_tree(root: u32, tree: &[u32], kill: bool, _probe: &mut Probe) {
        let sig = if kill { libc::SIGKILL } else { libc::SIGTERM };
        unsafe {
            libc::killpg(root as libc::pid_t, sig);
            // Processes that left the group (a `setsid`) are reached through the tree.
            for &pid in tree {
                libc::kill(pid as libc::pid_t, sig);
            }
        }
    }

    /// Stop what is left of the run's process group once its first process has ended.
    pub fn reap_group(root: u32) {
        let pgid = root as libc::pid_t;
        let alive = || unsafe { libc::killpg(pgid, 0) == 0 };
        if !alive() {
            return;
        }
        unsafe { libc::killpg(pgid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if alive() {
            unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
    }

    extern "C" fn on_signal(_: libc::c_int) {
        INTERRUPTED.store(true, Ordering::SeqCst);
    }

    pub fn catch_interrupts() {
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        unsafe {
            libc::signal(libc::SIGINT, handler);
            libc::signal(libc::SIGTERM, handler);
            libc::signal(libc::SIGHUP, handler);
        }
    }
}

#[cfg(not(unix))]
mod os {
    use super::{Limits, Probe};
    use std::process::Command;

    // Windows: CPUs, priority, the memory cap and the tree's end are the job object's (`Job`), set as the run starts.
    pub fn confine(_command: &mut Command, _limits: &Limits) {}

    #[cfg(windows)]
    pub struct Job(windows_sys::Win32::Foundation::HANDLE);

    #[cfg(windows)]
    impl Job {
        /// A job for `child`: killed when closed, its processes on the lab's CPUs at idle priority, its committed
        /// memory capped where `memory_max` is set.
        pub fn new(child: &std::process::Child, memory_max: Option<u64>, limits: &Limits) -> anyhow::Result<Job> {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::System::JobObjects::*;
            use windows_sys::Win32::System::Threading::{
                ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
            };
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    anyhow::bail!("CreateJobObjectW failed: {}", std::io::Error::last_os_error());
                }
                let job = Job(handle);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PRIORITY_CLASS;
                info.BasicLimitInformation.PriorityClass = match limits.nice {
                    10.. => IDLE_PRIORITY_CLASS,
                    1..=9 => BELOW_NORMAL_PRIORITY_CLASS,
                    0 => NORMAL_PRIORITY_CLASS,
                    _ => ABOVE_NORMAL_PRIORITY_CLASS,
                };
                let mask: usize = limits.cores.iter().filter(|c| **c < usize::BITS as usize).map(|c| 1usize << c).sum();
                if mask != 0 {
                    flags |= JOB_OBJECT_LIMIT_AFFINITY;
                    info.BasicLimitInformation.Affinity = mask;
                }
                if let Some(max) = memory_max {
                    flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                    info.JobMemoryLimit = max as usize;
                }
                let set = |info: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION| {
                    SetInformationJobObject(
                        job.0,
                        JobObjectExtendedLimitInformation,
                        info as *const _ as *const core::ffi::c_void,
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    ) != 0
                };
                info.BasicLimitInformation.LimitFlags = flags;
                // CPUs this machine does not have are refused: then the rest of the limits without them.
                if !set(&info) {
                    info.BasicLimitInformation.LimitFlags = flags & !JOB_OBJECT_LIMIT_AFFINITY;
                    if !set(&info) {
                        anyhow::bail!("SetInformationJobObject failed: {}", std::io::Error::last_os_error());
                    }
                }
                if AssignProcessToJobObject(job.0, child.as_raw_handle() as _) == 0 {
                    anyhow::bail!("AssignProcessToJobObject failed: {}", std::io::Error::last_os_error());
                }
                Ok(job)
            }
        }
    }

    #[cfg(windows)]
    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }

    pub fn signal_tree(root: u32, _tree: &[u32], _kill: bool, probe: &mut Probe) {
        probe.kill_tree(root);
    }

    pub fn reap_group(_root: u32) {}

    pub fn catch_interrupts() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_falling_through_the_kill_line_kills_even_a_run_already_being_stopped() {
        let mut w = MemoryWatch::default();
        assert_eq!(w.judge_at((8.0, 5.0), 9.0, false), Verdict::Fine);
        assert_eq!(w.judge_at((8.0, 5.0), 7.0, false), Verdict::Stop { below_gib: 8.0 });
        assert_eq!(w.judge_at((8.0, 5.0), 6.0, true), Verdict::Fine, "within the grace, above the kill line");
        assert_eq!(w.judge_at((8.0, 5.0), 4.0, true), Verdict::Kill { below_gib: 5.0 });
        let mut w = MemoryWatch::default();
        assert_eq!(w.judge_at((8.0, 5.0), 4.0, false), Verdict::Kill { below_gib: 5.0 });
    }

    #[test]
    fn a_closing_window_stops_a_run_gently_before_its_raised_kill_line_counts() {
        // The night's lines are 4 and 3, the day's 8 and 5; 4.5 GiB is fine at night, under both day lines.
        let mut w = MemoryWatch::default();
        assert_eq!(w.judge_at((4.0, 3.0), 4.5, false), Verdict::Fine);
        assert_eq!(w.judge_at((8.0, 5.0), 4.5, false), Verdict::Stop { below_gib: 8.0 }, "stopped, not killed");
        assert_eq!(w.judge_at((8.0, 5.0), 4.5, true), Verdict::Fine, "the stop goes on gently");
        assert_eq!(w.judge_at((8.0, 5.0), 2.5, true), Verdict::Kill { below_gib: 3.0 }, "under the night's own line");
        // Admitted under the night's kill line of 3, a run first read after 09:00 is stopped, not killed.
        let night = Limits { kill_below_gib: 3.0, ..Limits::at(&crate::machine::Config::default(), None).unwrap() };
        let mut w = MemoryWatch::new(&night);
        assert_eq!(w.judge_at((8.0, 5.0), 4.5, false), Verdict::Stop { below_gib: 8.0 });
        // A stop begun for a cap on the reading the window closed keeps that reading's line of 3.
        let mut w = MemoryWatch::default();
        w.judge_at((4.0, 3.0), 9.0, false);
        assert_eq!(w.judge_at((8.0, 5.0), 9.0, false), Verdict::Fine, "(a cap stops it here)");
        assert_eq!(w.judge_at((8.0, 5.0), 4.5, true), Verdict::Fine);
        assert_eq!(w.judge_at((8.0, 5.0), 2.5, true), Verdict::Kill { below_gib: 3.0 });
        // A stop begun at night under its kill line of 3 is not cut short by the day's 5.
        let mut w = MemoryWatch::default();
        assert_eq!(w.judge_at((4.0, 3.0), 3.5, false), Verdict::Stop { below_gib: 4.0 });
        assert_eq!(w.judge_at((8.0, 5.0), 3.5, true), Verdict::Fine);
        // Once the day's lines have held for a reading, they count in full.
        let mut w = MemoryWatch::default();
        w.judge_at((4.0, 3.0), 9.0, false);
        w.judge_at((8.0, 5.0), 9.0, false);
        assert_eq!(w.judge_at((8.0, 5.0), 4.5, false), Verdict::Kill { below_gib: 5.0 });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn processor_time_grows_while_a_process_works_and_a_start_time_names_it() {
        let me = std::process::id();
        let before = cpu_ticks(me).expect("this process's own ticks");
        let until = std::time::Instant::now() + Duration::from_millis(300);
        let mut x = 0u64;
        while std::time::Instant::now() < until {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        }
        assert!(x != 7);
        assert!(cpu_ticks(me).expect("ticks") > before, "300 ms of work shows as processor time");
        assert_eq!(start_time(me), start_time(me));
        assert_eq!(cpu_ticks(u32::MAX), None);
    }

    #[test]
    fn the_kernel_cap_leaves_the_watchdog_room_to_stop_a_run_first() {
        // 10 GiB capped: a tenth more is 11 GiB.
        assert_eq!(scope_memory_max(10.0), (11.0 * GIB) as u64);
        // 1 GiB capped: half a GiB more (a tenth would be less).
        assert_eq!(scope_memory_max(1.0), (1.5 * GIB) as u64);
    }
}
