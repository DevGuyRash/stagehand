//! Replay a fixture's recorded states in the mod's own simulation. A mod with another trace format can construct
//! a [`Capture`] itself. Only the starting state and measured duration reach the model, never the observed outcome.

use crate::calibrate::mean;
use crate::lua::{evidence_dir, lua_number, lua_string, write_whole};
use crate::machine::{Config, Wait};
use crate::session::events::number;
use crate::sim::{self, Outcome, SimRecord, SimSection};
use crate::verify::{Check, Report, Status};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The two event kinds emitted by the fixture and the meaning of each measurement.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaySection {
    pub snapshot: String,
    pub outcome: String,
    pub metrics: BTreeMap<String, Metric>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Metric {
    pub better: Better,
    /// Absolute difference from the game that counts as agreement, in this metric's units.
    #[serde(default)]
    pub tolerance: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Better {
    Higher,
    Lower,
}

#[derive(Debug, Serialize)]
pub struct Capture {
    /// Where the mod read these observations, retained in the replay evidence.
    pub origin: PathBuf,
    pub snapshots: Vec<Snapshot>,
    /// Windows that cannot be judged, and why (an id used twice, an outcome whose snapshot was never seen, no time
    /// between the two, a metric missing).
    pub aside: Vec<Aside>,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    /// Stable and unique within the capture. Also used to seed the rounds.
    pub name: String,
    pub start_ms: f64,
    pub state: Map<String, Value>,
    pub outcome: Option<Observation>,
}

#[derive(Debug, Serialize)]
pub struct Observation {
    pub end_ms: f64,
    pub metrics: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Aside {
    pub name: String,
    pub reason: String,
}

// Integers in a snapshot's state beyond this lose exactness as Lua numbers.
const MAX_EXACT: u64 = (1 << 53) - 1;

/// "line 3", or "lines 2, 4".
fn lines(seen: &[Seen]) -> String {
    let at: Vec<String> = seen.iter().map(|e| e.line.to_string()).collect();
    format!("{} {}", if at.len() == 1 { "line" } else { "lines" }, at.join(", "))
}

/// One snapshot or outcome event, by window.
struct Seen {
    line: usize,
    clock: Option<f64>,
    event: Map<String, Value>,
}

impl ReplaySection {
    /// Read the session's events in order. A window is a snapshot and its outcome: the same source and id, both
    /// timed by the fixture's own `clock_ms`. An unfinished window has no outcome; one that cannot be judged is set
    /// aside with its reason, and the rest are still read.
    pub fn read(&self, session: &Path) -> Result<Capture> {
        ensure!(
            !self.snapshot.is_empty() && !self.outcome.is_empty() && self.snapshot != self.outcome,
            "snapshot and outcome must name distinct event kinds"
        );
        let origin = session.join("events.jsonl");
        let file = std::fs::File::open(&origin).with_context(|| format!("open {}", origin.display()))?;
        let mut order = Vec::new();
        let mut starts = BTreeMap::<String, Vec<Seen>>::new();
        let mut ends = BTreeMap::<String, Vec<Seen>>::new();
        let mut aside = Vec::new();
        for (i, line) in BufReader::new(file).lines().enumerate() {
            let at = i + 1;
            let event: Map<String, Value> = serde_json::from_str(&line?)
                .with_context(|| format!("{}:{at}: not a JSON object", origin.display()))?;
            let kind = event.get("kind").and_then(Value::as_str).unwrap_or_default();
            let start = kind == self.snapshot;
            if !start && kind != self.outcome {
                continue;
            }
            let source = event.get("source").and_then(Value::as_str).filter(|s| !s.is_empty() && !s.contains('/'));
            let id = match event.get("id") {
                Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
                // Fixture identifiers spelled true or false remain the same textual keys.
                Some(Value::Bool(id)) => Some(id.to_string()),
                Some(Value::Number(n)) => {
                    n.as_f64().filter(|n| n.fract() == 0.0 && n.abs() <= MAX_EXACT as f64).map(|n| format!("{n:.0}"))
                }
                _ => None,
            };
            let (Some(source), Some(id)) = (source, id) else {
                let reason = match source {
                    None => format!("a {kind} event with no source (or one holding a /)"),
                    Some(source) => {
                        format!("a {kind} event from {source} with no id (a nonempty text or a whole number)")
                    }
                };
                aside.push(Aside { name: format!("events.jsonl:{at}"), reason });
                continue;
            };
            let name = format!("{source}/{id}");
            let clock = event.get("clock_ms").and_then(Value::as_f64).filter(|c| c.is_finite() && *c >= 0.0);
            if !starts.contains_key(&name) && !ends.contains_key(&name) {
                order.push(name.clone());
            }
            let seen = Seen { line: at, clock, event };
            if start { starts.entry(name).or_default().push(seen) } else { ends.entry(name).or_default().push(seen) }
        }
        let mut snapshots = Vec::new();
        for name in order {
            let opened = starts.remove(&name).unwrap_or_default();
            let closed = ends.remove(&name).unwrap_or_default();
            let mut set_aside = |reason: String| aside.push(Aside { name: name.clone(), reason });
            let snapshot = match <[Seen; 1]>::try_from(opened) {
                Ok([snapshot]) => snapshot,
                Err(opened) if opened.is_empty() => {
                    set_aside(format!("an outcome ({}) whose snapshot was never seen", lines(&closed)));
                    continue;
                }
                Err(opened) => {
                    set_aside(format!("its source used the id for {} snapshots ({})", opened.len(), lines(&opened)));
                    continue;
                }
            };
            let Some(start_ms) = snapshot.clock else {
                set_aside(format!("its snapshot (line {}) has no clock_ms (milliseconds, 0 or more)", snapshot.line));
                continue;
            };
            let mut state = snapshot.event;
            for k in ["kind", "source", "t_ms", "since_ms", "id", "clock_ms"] {
                state.remove(k);
            }
            let outcome = match closed.as_slice() {
                [] => None,
                [end] => {
                    let Some(end_ms) = end.clock else {
                        set_aside(format!("its outcome (line {}) has no clock_ms (milliseconds, 0 or more)", end.line));
                        continue;
                    };
                    if end_ms <= start_ms {
                        set_aside(format!("its outcome (line {}) comes no later than its snapshot", end.line));
                        continue;
                    }
                    let mut metrics = BTreeMap::new();
                    let mut missing = Vec::new();
                    for key in self.metrics.keys() {
                        match end.event.get(key).and_then(number) {
                            Some(n) if n.is_finite() => {
                                metrics.insert(key.clone(), n);
                            }
                            _ => missing.push(key.as_str()),
                        }
                    }
                    if !missing.is_empty() {
                        set_aside(format!(
                            "its outcome (line {}) gives no number for {}",
                            end.line,
                            missing.join(", ")
                        ));
                        continue;
                    }
                    Some(Observation { end_ms, metrics })
                }
                more => {
                    set_aside(format!("{} outcomes ({})", more.len(), lines(more)));
                    continue;
                }
            };
            snapshots.push(Snapshot { name, start_ms, state, outcome });
        }
        Ok(Capture { origin, snapshots, aside })
    }
}

#[derive(Debug)]
pub struct Options {
    pub root: PathBuf,
    pub evidence: Option<PathBuf>,
    pub rounds: Option<u64>,
    pub seed: Option<u32>,
    pub workers: Option<usize>,
    pub game: Option<PathBuf>,
    pub instructions: Option<u64>,
    pub wait: Wait,
    pub deadline: Option<Duration>,
}

/// Render only data that Kahlua can represent faithfully. A fresh table is built every time a round plays.
fn literal(v: &Value) -> Result<String> {
    Ok(match v {
        Value::Null => bail!("null has no Lua table value"),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            ensure!(
                n.as_u64().is_none_or(|i| i <= MAX_EXACT) && n.as_i64().is_none_or(|i| i.unsigned_abs() <= MAX_EXACT),
                "snapshot integer {n} exceeds Kahlua's exact range"
            );
            // A float as Lua reads back the same number (a negative zero computed, not folded into 0).
            match n.as_f64() {
                Some(f) if n.is_f64() => lua_number(f),
                _ => n.to_string(),
            }
        }
        Value::String(s) => lua_string(s),
        Value::Array(a) => format!("{{{}}}", a.iter().map(literal).collect::<Result<Vec<_>>>()?.join(",")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| Ok(format!("[{}]={}", lua_string(k), literal(v)?)))
                .collect::<Result<Vec<_>>>()?
                .join(",")
        ),
    })
}

/// A finished window that can be played: its span, and its state as a Lua table.
struct Playable<'a> {
    snapshot: &'a Snapshot,
    end: &'a Observation,
    span: f64,
    state: String,
}

/// The finished windows that can be played, and those that cannot, with why: no positive span, a declared metric
/// without a finite number from the game, or a state Lua cannot hold. A capture a mod built itself is held to the
/// same as one read from a session.
fn playable<'a>(capture: &'a Capture, metrics: &BTreeMap<String, Metric>) -> (Vec<Playable<'a>>, Vec<Aside>) {
    let (mut out, mut aside) = (Vec::new(), Vec::new());
    for s in &capture.snapshots {
        let Some(end) = &s.outcome else { continue };
        let mut set_aside = |reason: String| aside.push(Aside { name: s.name.clone(), reason });
        let span = end.end_ms - s.start_ms;
        if !(span.is_finite() && span > 0.0) {
            set_aside("no finite positive span between its snapshot and its outcome".into());
            continue;
        }
        let missing: Vec<&str> = metrics
            .keys()
            .filter(|k| !end.metrics.get(*k).is_some_and(|v| v.is_finite()))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            set_aside(format!("the game gave no number for {}", missing.join(", ")));
            continue;
        }
        match literal(&Value::Object(s.state.clone())) {
            Ok(state) => out.push(Playable { snapshot: s, end, span, state }),
            Err(e) => set_aside(format!("its state cannot be written as Lua: {e:#}")),
        }
    }
    (out, aside)
}

/// The simulation module the worker plays: a scenario for each playable window, each round calling the mod's
/// `replay(state, span_ms, round)` with a fresh copy of the state, and passing on only the declared metrics (a
/// boolean as 1 or 0), so anything else the model returns cannot fail the round.
fn module(windows: &[Playable], model: &str, metrics: &BTreeMap<String, Metric>) -> Result<String> {
    ensure!(!metrics.is_empty(), "replay needs at least one outcome metric");
    let mut lua = format!(
        "local replay = assert(require({}).replay, 'simulation module needs replay(state, span_ms, round)')\nlocal scenarios = {{}}\n",
        lua_string(model)
    );
    let mut names = BTreeSet::new();
    for w in windows {
        let name = &w.snapshot.name;
        ensure!(!name.is_empty() && names.insert(name), "empty or duplicate snapshot name {name:?}");
        writeln!(
            lua,
            "scenarios[#scenarios+1] = {{name={}, play=function(round) return replay({}, {}, round) end}}",
            lua_string(name),
            w.state,
            lua_number(w.span)
        )?;
    }
    lua.push_str("return {scenarios=scenarios, play=function(s, round)\n local m = s.play(round)\n");
    lua.push_str(" assert(type(m)=='table', 'replay must return a table of metrics')\n local out = {}\n");
    for (key, metric) in metrics {
        ensure!(
            !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
            "invalid simulation metric name {key:?}"
        );
        ensure!(metric.tolerance.is_finite() && metric.tolerance >= 0.0, "invalid tolerance for {key}");
        let k = lua_string(key);
        // Each in a block of its own, so any number of metrics stays within Lua's locals a function may hold.
        writeln!(
            lua,
            " do\n  local v = m[{k}]\n  if type(v)=='boolean' then v = v and 1 or 0 end\n  assert(type(v)=='number', 'missing replay metric {key}')\n  out[{k}] = v\n end"
        )?;
    }
    lua.push_str(" return {passed=true, metrics=out}\nend}\n");
    Ok(lua)
}

#[derive(Debug, Serialize)]
struct Comparison<'a> {
    snapshot: &'a str,
    span_ms: f64,
    metric: &'a str,
    game: f64,
    model_min: f64,
    model_mean: f64,
    model_max: f64,
    /// The share of the model's rounds kinder than the game (beyond the tolerance), and the share harsher.
    kinder: f64,
    harsher: f64,
    rounds: usize,
    verdict: &'static str,
}

/// The game played its window once and the model several rounds: each round is kinder than the game, harsher, or
/// within the tolerance of it. The model agrees unless every round was kinder, or every round harsher.
fn sides(game: f64, values: &[f64], metric: &Metric) -> (f64, f64, &'static str) {
    let exceeds = |a: f64, b: f64| {
        let delta = a - b;
        if delta != metric.tolerance {
            return delta > metric.tolerance;
        }
        // Recover the subtraction's rounding error if it landed exactly on the tolerance.
        let split = delta - a;
        (a - (delta - split)) + (-b - split) > 0.0
    };
    let n = values.len() as f64;
    let higher = values.iter().filter(|&&v| exceeds(v, game)).count() as f64 / n;
    let lower = values.iter().filter(|&&v| exceeds(game, v)).count() as f64 / n;
    let (kinder, harsher) = match metric.better {
        Better::Higher => (higher, lower),
        Better::Lower => (lower, higher),
    };
    let verdict = if kinder == 1.0 {
        "kinder"
    } else if harsher == 1.0 {
        "harsher"
    } else {
        "agrees"
    };
    (kinder, harsher, verdict)
}

/// Each playable window's rows, and the windows whose rounds did not all play (a round that raised, a run cut
/// short), set aside with the reason.
fn comparisons<'a>(
    windows: &[Playable<'a>],
    metrics: &'a BTreeMap<String, Metric>,
    record: &SimRecord,
) -> (Vec<Comparison<'a>>, Vec<Aside>) {
    let mut rows = Vec::new();
    let mut aside = Vec::new();
    let mut rounds = BTreeMap::<_, Vec<_>>::new();
    for r in &record.rounds {
        rounds.entry(r.scenario.as_str()).or_default().push(r);
    }
    let planned = record.plan.rounds as usize;
    for w in windows {
        let name = &w.snapshot.name;
        let played = rounds.get(name.as_str()).map(Vec::as_slice).unwrap_or_default();
        if let Some(r) = played.iter().find(|r| r.outcome == Outcome::Error) {
            aside.push(Aside { name: name.clone(), reason: format!("round {} raised: {}", r.round, r.note) });
            continue;
        }
        if played.len() != planned {
            aside.push(Aside { name: name.clone(), reason: format!("{} of {planned} rounds played", played.len()) });
            continue;
        }
        for (key, metric) in metrics {
            let game = w.end.metrics[key];
            let Some(values) = played.iter().map(|r| r.metrics.get(key).copied()).collect::<Option<Vec<f64>>>() else {
                aside.push(Aside { name: name.clone(), reason: format!("a round gave no {key}") });
                continue;
            };
            let (kinder, harsher, verdict) = sides(game, &values, metric);
            rows.push(Comparison {
                snapshot: &w.snapshot.name,
                span_ms: w.span,
                metric: key,
                game,
                model_min: values.iter().copied().fold(f64::INFINITY, f64::min),
                model_mean: mean(&values),
                model_max: values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                kinder,
                harsher,
                rounds: values.len(),
                verdict,
            });
        }
    }
    (rows, aside)
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\r', '\n'], " ")
}

/// Run the same guarded, seeded worker as sim, independently of the mod's baseline. The mod supplies its own
/// state decoder and model in `[sim].module.replay(state, span_ms, round)`, returning the round's metrics.
pub fn run(
    o: &Options,
    config: &Config,
    worker: Command,
    section: SimSection,
    metrics: &BTreeMap<String, Metric>,
    capture: &Capture,
    note: impl FnMut(&str),
) -> Result<sim::Finished> {
    let model = section.module.clone();
    let (windows, unfit) = playable(capture, metrics);
    let wrapper = module(&windows, &model, metrics)?;
    let dir = evidence_dir(&o.root, o.evidence.as_deref(), "replay")?;
    write_whole(&dir.join("capture.json"), &serde_json::to_string_pretty(capture)?)?;
    let pending: Vec<String> =
        capture.snapshots.iter().filter(|s| s.outcome.is_none()).map(|s| s.name.clone()).collect();
    let mut finished = if windows.is_empty() {
        let mut report = Report::new();
        report.checks.push(Check {
            name: "replay".into(),
            status: Status::Failed,
            detail: "no complete game window to play".into(),
            seconds: 0.0,
            log: Some(dir.join("capture.json")),
        });
        sim::Finished {
            dir: dir.clone(),
            report,
            summary: Vec::new(),
            recorded: None,
            interrupted: false,
            scorable: false,
        }
    } else {
        let sim_options = sim::Options {
            root: o.root.clone(),
            evidence: Some(dir.join("simulation")),
            only: None,
            rounds: o.rounds,
            first: None,
            hunt: None,
            seed: o.seed,
            set: Vec::new(),
            overlay: None,
            record: false,
            compare: None,
            workers: o.workers,
            game: o.game.clone(),
            instructions: o.instructions,
            wait: o.wait,
            deadline: o.deadline,
        };
        sim::run_section(&sim_options, config, worker, note, section, None, Some(&wrapper))?
    };
    // A run the machine stopped, or whose workers' check failed (a model that keeps state between rounds, rounds
    // missing), gives rounds that depend on how they were played: none of its windows is judged. Otherwise every
    // window whose rounds all played is judged, even when another's did not.
    let record = (!windows.is_empty()).then(|| SimRecord::read(&finished.dir).ok()).flatten();
    let untrusted = finished
        .report
        .checks
        .iter()
        .find(|c| {
            matches!(c.status, Status::Stopped | Status::NotRun) || (c.name == "workers" && c.status == Status::Failed)
        })
        .map(|c| format!("the simulation's {} check: {}", c.name, c.detail));
    let (rows, unplayed) = match (&record, &untrusted) {
        (Some(record), None) => comparisons(&windows, metrics, record),
        (Some(_), Some(why)) => {
            (Vec::new(), windows.iter().map(|w| Aside { name: w.snapshot.name.clone(), reason: why.clone() }).collect())
        }
        (None, _) => (Vec::new(), Vec::new()),
    };
    let unplayed: Vec<Aside> = unfit.into_iter().chain(unplayed).collect();
    let mut table = format!(
        "# Replay\n\nSimulation module `{model}` on capture `{}`.\n\n| Snapshot | Span (ms) | Metric | Game | Model least | Model mean | Model greatest | Kinder | Harsher | Rounds | Model |\n|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---|\n",
        capture.origin.display()
    );
    for r in &rows {
        writeln!(
            table,
            "| {} | {} | {} | {} | {} | {} | {} | {:.0}% | {:.0}% | {} | {} |",
            cell(r.snapshot),
            r.span_ms,
            r.metric,
            r.game,
            r.model_min,
            r.model_mean,
            r.model_max,
            r.kinder * 100.0,
            r.harsher * 100.0,
            r.rounds,
            r.verdict
        )?;
    }
    let count = |v: &str| rows.iter().filter(|r| r.verdict == v).count();
    let tally = json!({"comparisons": rows.len(), "agrees": count("agrees"), "kinder": count("kinder"), "harsher": count("harsher")});
    let line = format!(
        "{} metric comparisons: the model agrees in {}, is kinder than the game in every round in {} and harsher in every round in {}; {} unfinished windows, {} set aside",
        rows.len(),
        count("agrees"),
        count("kinder"),
        count("harsher"),
        pending.len(),
        capture.aside.len() + unplayed.len()
    );
    writeln!(table, "\n{line}.")?;
    if record.is_none() && !windows.is_empty() {
        table.push_str("\nThe simulation did not run: see [the run report](report.md).\n");
    } else if !finished.report.passed() {
        table.push_str("\nSee [the run report](report.md) for what went wrong in the simulation.\n");
    }
    let aside: Vec<&Aside> = capture.aside.iter().chain(&unplayed).collect();
    if !aside.is_empty() {
        table.push_str("\nSet aside:\n\n");
        for a in &aside {
            writeln!(table, "- {}: {}", cell(&a.name), cell(&a.reason))?;
        }
    }
    if !pending.is_empty() {
        table.push_str("\nUnfinished (no outcome):\n\n");
        for p in &pending {
            writeln!(table, "- {}", cell(p))?;
        }
    }
    write_whole(
        &dir.join("replay.json"),
        &serde_json::to_string_pretty(&json!({
            "model": model,
            "origin": capture.origin,
            "metrics": metrics,
            "comparisons": rows,
            "tally": tally,
            "unfinished": pending,
            "aside": aside,
        }))?,
    )?;
    write_whole(&dir.join("replay.md"), &table)?;
    finished.dir = dir.clone();
    finished.report.write(&dir)?;
    finished.summary = vec![format!("{line}; {}", dir.join("replay.md").display())];
    Ok(finished)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_built_by_hand_is_held_to_what_a_session_read_is() {
        let metrics: BTreeMap<String, Metric> =
            [("level".into(), Metric { better: Better::Higher, tolerance: 0.0 })].into();
        let window = |name: &str, start: f64, end: f64, game: Option<f64>, state: Value| Snapshot {
            name: name.into(),
            start_ms: start,
            state: state.as_object().unwrap().clone(),
            outcome: Some(Observation {
                end_ms: end,
                metrics: game.into_iter().map(|g| ("level".to_string(), g)).collect(),
            }),
        };
        let capture = Capture {
            origin: "hand".into(),
            snapshots: vec![
                window("good", 0.0, 5.0, Some(1.0), json!({"x": 1})),
                window("still", 5.0, 5.0, Some(1.0), json!({})),
                window("nan", f64::NAN, 5.0, Some(1.0), json!({})),
                window("silent", 0.0, 5.0, None, json!({})),
                window("unbounded", 0.0, 5.0, Some(f64::INFINITY), json!({})),
                window("null", 0.0, 5.0, Some(1.0), json!({"ok": null})),
                window("huge", 0.0, 5.0, Some(1.0), json!({"id": 76561198000000001_u64})),
                window("overflow", -f64::MAX, f64::MAX, Some(1.0), json!({})),
            ],
            aside: Vec::new(),
        };
        let (windows, aside) = playable(&capture, &metrics);
        assert_eq!(windows.iter().map(|w| w.snapshot.name.as_str()).collect::<Vec<_>>(), ["good"]);
        let reasons: Vec<(&str, &str)> = aside.iter().map(|a| (a.name.as_str(), a.reason.as_str())).collect();
        assert_eq!(reasons[0], ("still", "no finite positive span between its snapshot and its outcome"));
        assert_eq!(reasons[1], ("nan", "no finite positive span between its snapshot and its outcome"));
        assert_eq!(reasons[2], ("silent", "the game gave no number for level"));
        assert_eq!(reasons[3], ("unbounded", "the game gave no number for level"));
        assert!(
            reasons[4].0 == "null" && reasons[4].1.starts_with("its state cannot be written as Lua"),
            "{reasons:?}"
        );
        assert!(reasons[5].0 == "huge" && reasons[5].1.contains("exact range"), "{reasons:?}");
        assert_eq!(reasons[6], ("overflow", "no finite positive span between its snapshot and its outcome"));
        // Any number of metrics: each one's local lives in a block of its own.
        let many: BTreeMap<String, Metric> =
            (0..250).map(|i| (format!("m{i}"), Metric { better: Better::Lower, tolerance: 0.0 })).collect();
        let lua = module(&windows, "World", &many).unwrap();
        assert_eq!(lua.matches(" do\n  local v").count(), 250);
    }
}
