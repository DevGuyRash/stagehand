//! The machine governor: every project's lab keeps to the user's limits together.
//!
//! A heavy run (a game session, a JVM tool) takes a slot of the machine-wide lock and starts only when enough memory
//! is available; every run, heavy or not, is kept to the configured CPUs and priority and watched by the guard.

pub mod config;
pub mod guard;
pub mod lock;
pub mod memory;
pub mod queue;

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

/// Why a run can never start: even the most permissive complete gate (one real window/profile combination, or the
/// fallback without a window) requires strictly more available memory than this machine can provide.
fn never_fits(config: &Config, need_gib: f64, total: f64) -> Option<String> {
    let lowest = std::iter::once(config.at_minute(None))
        .chain(config.schedule.iter().filter_map(|w| config.window_minute(w).map(|m| config.at(m))))
        .map(|c| lock::start_gate(c.memory.start_above_gib, c.memory.stop_below_gib, need_gib))
        .fold(f64::INFINITY, f64::min);
    (lowest >= total).then(|| {
        format!(
            "this run needs more than this machine's {total:.1} GiB of memory (start gate: above {lowest:.1} GiB \
             available); lower a memory floor or request smaller heaps"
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

/// What is entering the shared line. Do not infer a session from a program name or a heap estimate:
/// an ordinary `hold` may have exactly the same name and need.
#[derive(Clone, Copy)]
pub(super) enum Launch<'a> {
    Job(&'a str),
    Session,
}

impl<'a> Launch<'a> {
    fn label(self) -> &'a str {
        match self {
            Self::Job(label) => label,
            Self::Session => "session",
        }
    }
}

/// [`start_heavy`] for a run that will itself take `need_gib` of memory as it gets going (a session's heaps): it starts
/// only while that much is available above the stop line as well. This check does not reserve physical memory.
pub fn start_heavy_needing(
    config: &Config,
    command: &str,
    need_gib: f64,
    wait: Wait,
    note: impl FnMut(&str),
) -> Result<std::result::Result<Held, NotRun>> {
    start(config, Launch::Job(command), need_gib, wait, note)
}

/// A game holds the one startup permit until its server and all requested clients are ready.
pub(crate) fn start_session(
    config: &Config,
    need_gib: f64,
    wait: Wait,
    note: impl FnMut(&str),
) -> Result<std::result::Result<Held, NotRun>> {
    start(config, Launch::Session, need_gib, wait, note)
}

fn start(
    config: &Config,
    launch: Launch<'_>,
    need_gib: f64,
    wait: Wait,
    mut note: impl FnMut(&str),
) -> Result<std::result::Result<Held, NotRun>> {
    let started = Instant::now();
    let mut probe = memory::Probe::new();
    let mut last = String::new();
    let mut said = Instant::now();
    if let Some(why) = never_fits(config, need_gib, config::Machine::current().memory_gib) {
        return Ok(Err(NotRun { reason: why }));
    }
    // A place in line, taken at the first try and kept until the run is let in or gives up.
    let mut ticket: Option<queue::Ticket> = None;
    let until = match wait {
        Wait::Up(max) => started.checked_add(max),
        _ => None,
    };
    loop {
        // Each try waits for the admission lock no longer than the run may still wait (a run that may not wait, a
        // moment).
        let within = match (wait, until) {
            (Wait::No, _) => Duration::from_millis(500),
            (_, Some(t)) => t.saturating_duration_since(Instant::now()).clamp(Duration::from_millis(50), ADMISSION_TRY),
            _ => ADMISSION_TRY,
        };
        let reason = match lock::try_admit_launch(config, launch, need_gib, within, until, &mut ticket, &mut probe)? {
            Ok(held) => return Ok(Ok(held)),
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
        let pause = Duration::from_millis(500);
        std::thread::sleep(until.map_or(pause, |t| t.saturating_duration_since(Instant::now()).min(pause)));
    }
}

/// How long one try waits at most for the admission lock.
const ADMISSION_TRY: Duration = Duration::from_secs(2);

#[cfg(test)]
mod tests {
    use super::config::{Profile, Window};
    use super::{Config, never_fits};

    #[test]
    fn a_run_that_needs_more_than_the_start_line_leaves_waits_for_room_above_the_stop_line() {
        // A session of a 3 GiB server and a 4 GiB client (7 GiB): on 16 GiB the lines are 3.9 and 1.9, so it waits
        // for 8.9; on 64 GiB (16 and 8) the start line already leaves room. A run that says nothing keeps the line.
        assert!((super::lock::start_gate(3.9, 1.9, 7.0) - 8.9).abs() < 1e-9);
        assert_eq!(super::lock::start_gate(16.0, 8.0, 7.0), 16.0);
        assert_eq!(super::lock::start_gate(3.9, 1.9, 0.0), 3.9);
    }

    const TOTAL: f64 = 16.0;

    fn two_lanes(start: f64, stop: f64) -> Config {
        let mut c = Config::default();
        c.locks.heavy_slots = 2;
        c.memory.start_above_gib = start;
        c.memory.stop_below_gib = stop;
        c.memory.kill_below_gib = 1.0;
        c
    }

    fn night(start: f64, stop: f64) -> Window {
        Window {
            from: "22:00".into(),
            to: "06:00".into(),
            start_above_gib: Some(start),
            stop_below_gib: Some(stop),
            ..Window::default()
        }
    }

    #[test]
    fn equality_with_total_memory_cannot_satisfy_the_strict_start_gate() {
        // Either branch of the same gate can make a slot unusable.
        for (start, stop, heap) in [(16.0, 2.0, 4.0), (16.0, 2.0, 0.0), (12.0, 12.0, 4.0)] {
            let refusal =
                never_fits(&two_lanes(start, stop), heap, TOTAL).expect("cannot ever pass the strict start gate");
            assert!(refusal.contains("16.0 GiB"), "{refusal}");
        }
        assert!(never_fits(&two_lanes(15.9, 2.0), 4.0, TOTAL).is_none());
        assert!(never_fits(&two_lanes(12.0, 12.0), 3.9, TOTAL).is_none());
    }

    #[test]
    fn a_feasible_later_window_or_profile_is_not_never_fit() {
        let mut c = two_lanes(20.0, 2.0);
        c.schedule.push(night(14.0, 3.0));
        assert_eq!(c.at(21 * 60).memory.start_above_gib, 20.0);
        assert_eq!(c.at(23 * 60).memory.start_above_gib, 14.0);
        assert!(never_fits(&c, 4.0, TOTAL).is_none());
        c.profiles.insert("strict".into(), Profile { start_above_gib: Some(16.0), ..Profile::default() });
        c.profiles.insert("fits".into(), Profile { start_above_gib: Some(15.0), ..Profile::default() });
        assert!(never_fits(&c.with_profile("strict").unwrap(), 4.0, TOTAL).is_some());
        assert!(never_fits(&c.with_profile("fits").unwrap(), 4.0, TOTAL).is_none());
    }

    #[test]
    fn gate_cannot_mix_one_windows_low_stop_with_another_windows_low_start() {
        let mut c = two_lanes(16.0, 2.0);
        c.schedule.push(night(15.0, 13.0));
        assert!(never_fits(&c, 4.0, TOTAL).is_some());
    }
}
