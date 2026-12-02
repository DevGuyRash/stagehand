//! The machine governor: every project's lab keeps to the user's limits together.
//!
//! A heavy run (a game session, a JVM tool) takes a slot of the machine-wide lock and starts only when enough memory
//! is available; every run, heavy or not, is kept to the configured CPUs and priority and watched by the guard.

pub mod config;
pub mod guard;
pub mod lock;
pub mod memory;

pub use config::{Config, OnLow};
pub use guard::{Enforcement, Guarded, Limits, MemoryWatch, Outcome, Stop, Verdict};
pub use lock::{Busy, Held};

use anyhow::Result;
use std::time::{Duration, Instant};

/// Why a heavy run did not start.
#[derive(Debug, Clone)]
pub struct NotRun {
    pub reason: String,
}

impl std::fmt::Display for NotRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// How long a heavy run may wait for its turn: not at all, without end, or up to a time.
#[derive(Debug, Clone, Copy)]
pub enum Wait {
    No,
    Forever,
    Up(Duration),
}

impl Wait {
    pub fn from_config(config: &Config) -> Wait {
        match config.memory.on_low {
            OnLow::Wait => Wait::Forever,
            OnLow::Fail => Wait::No,
        }
    }
}

/// The memory a heavy run starts above: the start line, or, for a run that will take `need_gib` itself, that much
/// above the stop line where that is more.
fn start_gate(start_above_gib: f64, stop_below_gib: f64, need_gib: f64) -> f64 {
    start_above_gib.max(stop_below_gib + need_gib)
}

/// Why a run that needs `need_gib` can never start on this machine: at no time of day (in no window, nor under the
/// machine's own limits) does its need fit above the stop line within the machine's memory.
fn never_fits(config: &Config, need_gib: f64) -> Option<String> {
    if need_gib <= 0.0 {
        return None;
    }
    let total = config::Machine::current().memory_gib;
    let lowest = std::iter::once(config.at_minute(None))
        .chain(config.schedule.iter().filter_map(|w| config.window_minute(w).map(|m| config.at(m))))
        .map(|c| c.memory.stop_below_gib)
        .fold(f64::INFINITY, f64::min);
    (lowest + need_gib >= total).then(|| {
        format!(
            "this run needs {need_gib:.1} GiB above the stop line at {lowest}, more than this machine's {total:.1} GiB \
             of memory: give it smaller heaps or lower the stop line"
        )
    })
}

/// Wait for a heavy slot and enough memory, as `wait` allows. The lock is taken first and memory read after, so a
/// run that just ended has given its memory back before the next one is judged. The slots and the memory a run needs
/// are those of the time it tries (a window of the schedule may open or close while it waits), and the run is held to
/// the limits of the minute it was admitted at ([`Held::at`]; [`Limits::admitted`]). `note` hears why the run waits
/// whenever that changes, and once a minute while it does not.
pub fn start_heavy(
    config: &Config,
    command: &str,
    wait: Wait,
    note: impl FnMut(&str),
) -> Result<std::result::Result<Held, NotRun>> {
    start_heavy_needing(config, command, 0.0, wait, note)
}

/// [`start_heavy`] for a run that will itself take `need_gib` of memory as it gets going (a session's heaps): it starts
/// only while that much is available above the stop line as well, so the guard does not stop it as it grows.
pub fn start_heavy_needing(
    config: &Config,
    command: &str,
    need_gib: f64,
    wait: Wait,
    mut note: impl FnMut(&str),
) -> Result<std::result::Result<Held, NotRun>> {
    let started = Instant::now();
    let mut probe = memory::Probe::new();
    let mut last = String::new();
    let mut said = Instant::now();
    if let Some(why) = never_fits(config, need_gib) {
        return Ok(Err(NotRun { reason: why }));
    }
    loop {
        let reason = match lock::try_take(config, command)? {
            Ok(held) => {
                let now = config.at_minute(held.at);
                let (start, stop) = (now.memory.start_above_gib, now.memory.stop_below_gib);
                let gate = start_gate(start, stop, need_gib);
                let available = probe.available_gib();
                if available > gate {
                    return Ok(Ok(held));
                }
                drop(held);
                if gate > start {
                    format!(
                        "memory: {available:.1} GiB available; this run needs {need_gib:.1} GiB above the stop line at \
                         {stop}, so it starts above {gate:.1}"
                    )
                } else {
                    format!("memory: {available:.1} GiB available, a heavy run starts above {start}")
                }
            }
            Err(busy) => busy.to_string(),
        };
        let waited = started.elapsed();
        match wait {
            Wait::No => return Ok(Err(NotRun { reason })),
            Wait::Up(max) if waited >= max => {
                return Ok(Err(NotRun { reason: format!("{reason} (after waiting {} s)", waited.as_secs()) }));
            }
            _ => {}
        }
        if guard::interrupted() {
            return Ok(Err(NotRun { reason: format!("interrupted while waiting: {reason}") }));
        }
        if reason != last || said.elapsed() >= Duration::from_secs(60) {
            note(&format!("waiting: {reason}"));
            last = reason;
            said = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_run_that_needs_more_than_the_start_line_leaves_waits_for_room_above_the_stop_line() {
        // A session of a 3 GiB server and a 4 GiB client (7 GiB): on 16 GiB the lines are 3.9 and 1.9, so it waits
        // for 8.9; on 64 GiB (16 and 8) the start line already leaves room. A run that says nothing keeps the line.
        assert!((super::start_gate(3.9, 1.9, 7.0) - 8.9).abs() < 1e-9);
        assert_eq!(super::start_gate(16.0, 8.0, 7.0), 16.0);
        assert_eq!(super::start_gate(3.9, 1.9, 0.0), 3.9);
    }
}
