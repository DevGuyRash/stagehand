//! Running a process tree under the machine's limits: its CPUs and priority, a memory cap the kernel holds where the
//! platform lets it, and a watchdog that stops the whole tree when memory runs low, the run outgrows its cap, its
//! deadline passes or the lab is interrupted.

use super::config::{Config, Enforce, parse_cores};
use super::memory::{GIB, Probe};
use anyhow::{Context, Result};
use std::process::{Child, Command, ExitStatus};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The limits a run is held to, read from the user's configuration.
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
}

impl Limits {
    pub fn from_config(config: &Config) -> Result<Limits> {
        let m = &config.memory;
        Ok(Limits {
            start_above_gib: m.start_above_gib,
            stop_below_gib: m.stop_below_gib,
            kill_below_gib: m.kill_below_gib,
            run_max_gib: m.run_max_gib,
            poll: Duration::from_millis(m.poll_ms),
            grace: Duration::from_secs(m.grace_s),
            cores: parse_cores(&config.cpu.cores)?,
            nice: config.cpu.nice,
            enforce: config.enforce,
        })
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
        Enforcement::Soft => Command::new(command.get_program()),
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

/// When the kernel started `pid` (Linux: field 22 of `/proc/<pid>/stat`): what tells a process apart from a later one
/// given the same number. `None` where there is no such process (or no `/proc`).
pub fn start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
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
}

impl Guarded {
    /// Start `command` (from `prepare`, its streams set).
    pub fn spawn(mut command: Command, enforcement: Enforcement, limits: &Limits) -> Result<Guarded> {
        let child = command.spawn().with_context(|| format!("start {}", command.get_program().to_string_lossy()))?;
        Ok(Guarded { child, enforcement, limits: limits.clone(), probe: Probe::new() })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Wait for the run to end, stopping it when a limit is crossed. Whatever is left of its process group when it
    /// ends is stopped as well, so no process it started outlives it.
    pub fn watch(mut self, deadline: Option<Duration>) -> Result<Outcome> {
        let started = Instant::now();
        let mut next_probe = started;
        let mut stopping: Option<Stop> = None;
        let mut kill_at: Option<Instant> = None;
        loop {
            if let Some(status) = self.child.try_wait()? {
                os::reap_group(self.child.id());
                return Ok(match stopping {
                    Some(stop) => Outcome::Stopped { stop, status },
                    None => Outcome::Exited(status),
                });
            }
            let now = Instant::now();
            if stopping.is_none() {
                let mut found: Option<(Stop, bool)> = None;
                if interrupted() {
                    found = Some((Stop::Interrupted, false));
                } else if let Some(d) = deadline
                    && now - started >= d
                {
                    found = Some((Stop::Deadline { after: d }, false));
                } else if now >= next_probe {
                    next_probe = now + self.limits.poll;
                    let available = self.probe.available_gib();
                    if available < self.limits.kill_below_gib {
                        found = Some((
                            Stop::Critical { available_gib: available, below_gib: self.limits.kill_below_gib },
                            true,
                        ));
                    } else if available < self.limits.stop_below_gib {
                        found = Some((
                            Stop::Low { available_gib: available, below_gib: self.limits.stop_below_gib },
                            false,
                        ));
                    } else if let Some(max) = self.limits.run_max_gib {
                        let used = self.probe.tree(self.child.id()).values().sum::<u64>() as f64 / GIB;
                        if used > max {
                            found = Some((Stop::Cap { used_gib: used, max_gib: max }, false));
                        }
                    }
                }
                if let Some((stop, at_once)) = found {
                    if at_once {
                        self.signal_tree(true);
                    } else {
                        self.signal_tree(false);
                        kill_at = Some(now + self.limits.grace);
                    }
                    stopping = Some(stop);
                }
            } else if kill_at.is_some_and(|t| now >= t) {
                self.signal_tree(true);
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
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let mut set: libc::cpu_set_t = std::mem::zeroed();
                    libc::CPU_ZERO(&mut set);
                    for &c in &cores {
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

    // Windows: CPU affinity, a job object's memory limit and kill-on-close come in a later change; until then the
    // watchdog alone holds the limits and ends the tree it finds.
    pub fn confine(_command: &mut Command, _limits: &Limits) {}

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
    fn the_kernel_cap_leaves_the_watchdog_room_to_stop_a_run_first() {
        // 10 GiB capped: a tenth more is 11 GiB.
        assert_eq!(scope_memory_max(10.0), (11.0 * GIB) as u64);
        // 1 GiB capped: half a GiB more (a tenth would be less).
        assert_eq!(scope_memory_max(1.0), (1.5 * GIB) as u64);
    }
}
