//! The machine governor: every project's lab keeps to the user's limits together.
//!
//! A heavy run (a game session, a JVM tool) takes a slot of the machine-wide lock and starts only when enough memory
//! is available; every run, heavy or not, is kept to the configured CPUs and priority and watched by the guard.

pub mod config;
pub mod guard;
pub mod lock;
pub mod memory;

pub use config::{Config, OnLow};
pub use guard::{Enforcement, Guarded, Limits, Outcome, Stop};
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

/// Wait for a heavy slot and enough memory, as `wait` allows. The lock is taken first and memory read after, so a
/// run that just ended has given its memory back before the next one is judged. The slots and the memory a run needs
/// are those of the time it tries (a window of the schedule may open or close while it waits). `note` hears why the
/// run waits whenever that changes, and once a minute while it does not.
pub fn start_heavy(
    config: &Config,
    command: &str,
    wait: Wait,
    mut note: impl FnMut(&str),
) -> Result<std::result::Result<Held, NotRun>> {
    let started = Instant::now();
    let mut probe = memory::Probe::new();
    let mut last = String::new();
    let mut said = Instant::now();
    loop {
        let now = config.now();
        let reason = match lock::try_take(&now.locks, command)? {
            Ok(held) => {
                let available = probe.available_gib();
                if available > now.memory.start_above_gib {
                    return Ok(Ok(held));
                }
                drop(held);
                format!("memory: {available:.1} GiB available, a heavy run starts above {}", now.memory.start_above_gib)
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
