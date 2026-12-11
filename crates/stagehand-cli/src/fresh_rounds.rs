//! An honest cold-start baseline. A round is the complete suite in a new guarded game session, never a reset in Lua.

use super::{SessionArgs, SuiteOutcome, measured_round_rate, play_at, scenario_spec};
use anyhow::{Result, ensure};
use serde_json::json;
use stagehand::machine::guard;
use stagehand::scenario::Scenario;
use stagehand::session::{Evidence, FreshModInputs, Interrupted};
use stagehand::verify::{Check, Report, Status};
use std::path::Path;
use std::time::Instant;

fn pending_rounds(count: u32) -> Vec<Check> {
    (1..=count)
        .map(|n| Check {
            name: format!("round-{n:02}"),
            status: Status::NotRun,
            detail: "not started".into(),
            seconds: 0.0,
            log: None,
        })
        .collect()
}

/// Adjudicate one attempt and mark later slots blocked on an error, without any evidence IO.
fn record_round(pending: &mut [Check], measured: &mut usize, run: Result<SuiteOutcome>, report: Option<&Path>) -> i32 {
    let (check, later) = pending.split_first_mut().expect("one pending fresh round");
    let (code, status, detail) = match run {
        Ok(run) if run.raw_event_error.is_some() => {
            // Even passing cases are not a completed round without their original event archive.
            let (code, status) =
                if run.status == Status::Passed { (1, Status::Failed) } else { (run.code, run.status) };
            let error = run.raw_event_error.expect("archive write error");
            (code, status, format!("exit {code}; raw event archive incomplete: {error}; round not measured"))
        }
        Ok(run) => {
            *measured += usize::from(run.measured);
            let (code, status) = (run.code, run.status);
            let detail = if let Some(not_run) = run.not_admitted {
                format!("exit {code}; not admitted: {not_run}")
            } else if let Some(report) = report {
                format!("exit {code}; {}", report.display())
            } else {
                format!("exit {code}; no round report, see the command's diagnostic output")
            };
            (code, status, detail)
        }
        Err(error) if error.is::<Interrupted>() => (130, Status::Stopped, format!("{error:#}")),
        Err(error) => (1, Status::Failed, format!("{error:#}")),
    };
    check.status = status;
    check.detail = detail;
    if code != 0 {
        let reason = format!("{} did not pass (exit {code})", check.name);
        for later in later {
            later.detail.clone_from(&reason);
        }
    }
    code
}

pub(super) fn play(args: &SessionArgs, scenarios: &[Scenario], count: u32, require_lockstep: bool) -> Result<i32> {
    let spec = scenario_spec(args, scenarios, require_lockstep, None)?;
    for scenario in scenarios {
        ensure!(!scenario.steps.is_empty(), "fresh round scenario {:?} has no steps", scenario.name);
    }
    let mut evidence = Evidence::for_mods(&args.evidence, &spec.mods)?;
    let root = evidence.claim()?.to_owned();
    let started = Instant::now();
    let mut report = Report::new();
    report.checks = pending_rounds(count);
    report.write(&root)?;

    let mut fresh_mod_inputs = (!spec.mods.is_empty()).then(FreshModInputs::default);
    let mut attempted = 0;
    let mut measured = 0;
    let mut exit = 0;
    for i in 0..report.checks.len() {
        if guard::interrupted() {
            exit = 130;
            for later in &mut report.checks[i..] {
                later.detail = "interrupted before starting this round".into();
            }
            break;
        }
        evidence.claim()?;
        let at = Instant::now();
        let name = &report.checks[i].name;
        let dir = root.join(name);
        eprintln!("stagehand: starting fresh {name} of {count}");
        attempted += 1;
        let run = play_at(args, scenarios, &spec, &dir, require_lockstep, None, fresh_mod_inputs.as_mut());
        let round_report = dir.join("report.md");
        let report_hint = round_report.is_file().then_some(round_report.as_path());
        let code = record_round(&mut report.checks[i..], &mut measured, run, report_hint);
        let check = &mut report.checks[i];
        if fresh_mod_inputs.as_ref().is_some_and(FreshModInputs::changed) {
            check.detail.push_str("; staged mod inputs changed; throughput is not comparable");
        }
        check.seconds = at.elapsed().as_secs_f64();
        let log = dir.join("events.jsonl");
        check.log = log.is_file().then_some(log);
        if code != 0 {
            exit = code;
            break;
        }
        report.write(evidence.claim()?)?;
    }

    let wall_seconds = started.elapsed().as_secs_f64();
    let passed = report.count(Status::Passed);
    let inputs_changed = fresh_mod_inputs.as_ref().is_some_and(FreshModInputs::changed);
    let rate = measured_round_rate(wall_seconds, measured, passed).filter(|_| !inputs_changed);
    let mut metric = json!({
        "mode": "fresh-session",
        "require_lockstep": require_lockstep,
        "requested_rounds": count,
        "attempted_rounds": attempted,
        "measured_rounds": measured,
        "passed_rounds": passed,
        "wall_seconds": wall_seconds,
        "throughput_available": rate.is_some(),
        "passed_rounds_per_hour": rate,
        "exit_code": exit,
    });
    if let Some(inputs) = fresh_mod_inputs {
        metric["staged_mod_inputs_changed"] = json!(inputs_changed);
        if let Some(hash) = inputs.sha256() {
            metric["staged_mods_sha256"] = json!(hash);
        }
    }
    let root = evidence.claim()?;
    report.write(root)?;
    stagehand::lua::write_whole(&root.join("rounds.json"), &(serde_json::to_string_pretty(&metric)? + "\n"))?;
    eprintln!(
        "stagehand: {passed}/{count} fresh rounds passed in {wall_seconds:.3} s; see {}",
        root.join("rounds.json").display()
    );
    Ok(exit)
}

#[cfg(test)]
#[test]
fn missing_raw_archive_excludes_its_pass_and_blocks_later_rounds() {
    let mut report = Report::new();
    report.checks = pending_rounds(3);
    let mut measured = 0;
    let nominal_pass =
        || SuiteOutcome { code: 0, status: Status::Passed, measured: true, not_admitted: None, raw_event_error: None };
    assert_eq!(record_round(&mut report.checks, &mut measured, Ok(nominal_pass()), None), 0);

    let failure = SuiteOutcome { raw_event_error: Some("test archive IO failure".into()), ..nominal_pass() };
    assert_eq!(record_round(&mut report.checks[1..], &mut measured, Ok(failure), None), 1);
    assert_eq!(report.checks[0].status, Status::Passed);
    assert_eq!(report.checks[1].status, Status::Failed);
    assert!(report.checks[1].detail.contains("raw event archive incomplete: test archive IO failure"));
    assert_eq!(report.checks[2].status, Status::NotRun);
    assert_eq!(report.checks[2].detail, "round-02 did not pass (exit 1)");

    let passed = report.count(Status::Passed);
    assert_eq!((measured, passed), (1, 1));
    assert_eq!(measured_round_rate(4.0, measured, passed), Some(900.0));
}
