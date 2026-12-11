//! Deliberate reuse of a fixture's scoped state, not a game reset.
//!
//! The ordinary scenario executor owns the session and evaluates each reset/case. This module only validates
//! the opt-in contract and writes counts once that executor has finished the session.

use super::measured_round_rate;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use stagehand::scenario::Scenario;
use stagehand::session::Side;
use std::path::Path;
use std::time::Duration;

const MAX_ROUNDS: usize = 32;
const MAX_START_ATTEMPTS: u32 = 3;
const MAX_RESET_STEPS: usize = 16;
const MAX_DECLARED_RESET_SECONDS: f64 = 300.0;

pub(super) fn check(reset: &Scenario, cases: &[Scenario], attempts: u32) -> Result<()> {
    ensure!((1..=MAX_ROUNDS).contains(&cases.len()), "--reset requires 1 to {MAX_ROUNDS} case files");
    ensure!(
        (1..=MAX_START_ATTEMPTS).contains(&attempts),
        "--reset requires --attempts in 1..={MAX_START_ATTEMPTS}; the reset itself is never retried"
    );
    ensure!(
        (1..=MAX_RESET_STEPS).contains(&reset.steps.len()),
        "reset scenario {:?} must have 1 to {MAX_RESET_STEPS} steps",
        reset.name
    );
    for case in cases {
        ensure!(!case.steps.is_empty(), "warm round scenario {:?} has no steps", case.name);
    }
    let declared: f64 = reset.steps.iter().map(|step| step.wait_s.unwrap_or(step.timeout_s.unwrap_or(60.0))).sum();
    ensure!(
        declared <= MAX_DECLARED_RESET_SECONDS,
        "reset scenario {:?} declares over {MAX_DECLARED_RESET_SECONDS} s of waits and step timeouts",
        reset.name
    );

    let last = reset.steps.last().expect("checked reset is not empty");
    let send = last.send.as_deref().and_then(|send| send.split_once(' '));
    ensure!(
        !last.fails && send.is_some_and(|(target, line)| Side::parse(target).is_some() && !line.trim().is_empty()),
        "reset scenario {:?} must end with a successful send with an exact then_event",
        reset.name
    );
    let witness = last.then_event.as_ref().context("reset's final send must have an exact then_event")?;
    let field = witness
        .field
        .as_deref()
        .filter(|field| !field.trim().is_empty())
        .context("reset's final then_event must name an observed state field")?;
    ensure!(witness.equals.is_some(), "reset's final then_event must use equals for the observed state field");
    // EventLog's envelope and the OBS header are supplied independently of the observation payload.
    ensure!(
        !matches!(
            field,
            "t_ms"
                | "since_ms"
                | "source"
                | "kind"
                | "command_observation"
                | "seq"
                | "update"
                | "world_age_hours"
                | "actor"
        ),
        "reset's final then_event must assert state, not receipt metadata {field:?}"
    );
    ensure!(
        !witness.kind.is_empty() && !witness.kind.chars().any(char::is_whitespace),
        "reset's final then_event must name one non-empty observation kind"
    );
    ensure!(
        witness.source.as_deref().is_none_or(|source| Side::parse(source).is_some_and(|side| side.source() == source)),
        "reset's final then_event.source must name the server or a numbered client"
    );
    Ok(())
}

pub(super) fn round_name(index: usize, case: &str) -> String {
    format!("round-{:02}: {case}", index + 1)
}

#[derive(Default)]
pub(super) struct Counts {
    pub(super) reset_attempts: usize,
    pub(super) reset_passes: usize,
    pub(super) case_attempts: usize,
    pub(super) case_verdicts: usize,
    pub(super) case_passes: usize,
}

impl Counts {
    pub(super) fn write(
        &self,
        dir: &Path,
        count: usize,
        elapsed: Duration,
        require_lockstep: bool,
        qualified: bool,
    ) -> Result<()> {
        let wall_seconds = elapsed.as_secs_f64();
        let passed = qualified.then_some(self.case_passes);
        let measured = if qualified { self.case_verdicts } else { 0 };
        let rate = measured_round_rate(wall_seconds, measured, self.case_passes);
        let metric = json!({
            "mode": "warm-reset",
            "require_lockstep": require_lockstep,
            "requested_rounds": count,
            "attempted_resets": self.reset_attempts,
            "passed_resets": self.reset_passes,
            "attempted_rounds": self.case_attempts,
            "measured_rounds": measured,
            "case_passes": self.case_passes,
            "passed_rounds": passed,
            "wall_seconds": wall_seconds,
            "throughput_available": rate.is_some(),
            "passed_rounds_per_hour": rate,
        });
        stagehand::lua::write_whole(&dir.join("rounds.json"), &(serde_json::to_string_pretty(&metric)? + "\n"))
    }
}
