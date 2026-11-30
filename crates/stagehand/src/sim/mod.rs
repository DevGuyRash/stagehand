//! Hermetic simulations: a mod's own world played round by round in kahlua-rs, outside the game.
//!
//! A mod's `stagehand.toml` names, under `[sim]`, a Lua module that returns its scenarios and
//! `play(scenario, round, settings)`. stagehand works out which rounds to play ([`Plan`]), plays them in a child process
//! under the machine's guard ([`worker`]), where kahlua-rs's workers claim rounds as they go and every round is reseeded
//! before it is played, and judges what came back ([`judge`]):
//!
//! - **the ratchet** (a plain run): each scenario must pass at least as many rounds as its baseline file records, and
//!   every hunted round recorded as passed must still pass;
//! - **every round** (other rounds, another seed or settings): every round played must pass;
//! - **the hunt** (`--hunt N`): the N rounds past the recorded ones, searched for rounds the mod loses.
//!
//! `--record` writes what a run measured into the baseline file, and `--compare` checks every round against another
//! run's (another environment, machine or build of the mod): the same outcome, fingerprint and metrics.

pub mod worker;

use crate::machine::{self, Config, Limits, Wait, guard};
use crate::package::Project;
use crate::verify::{Check, Report, Status};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The chunk every worker runs: it loads the mod's module and plays the rounds it claims.
pub const DRIVER: &str = include_str!("driver.lua");

/// The highest round a run may reach: the driver's arithmetic is exact far beyond it.
const MAX_ROUND: u64 = 1_000_000;

const BASELINE_HEADER: &str = "\
# The simulation's record (`stagehand sim`): rounds passed out of `rounds` per scenario, and the rounds the hunt found
# (`stagehand sim --hunt N`), each played on every plain run. A plain run fails when a scenario passes fewer rounds than
# recorded here, or when a hunted round recorded as passed is lost. `stagehand sim --record` writes what a run measured.

";

/// The Kahlua environment the rounds run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    /// The game's own: its `stdlib.lua`, natives and limits, read from the install.
    #[default]
    Pz,
    /// Upstream Kahlua2's.
    Kahlua2,
}

impl std::fmt::Display for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Environment::Pz => "pz",
            Environment::Kahlua2 => "kahlua2",
        })
    }
}

/// `[sim]` in a mod's `stagehand.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimSection {
    /// The simulation module, by its `require` name.
    pub module: String,
    /// Where `require` looks, in order, from the project's root.
    #[serde(default)]
    pub roots: Vec<PathBuf>,
    #[serde(default)]
    pub environment: Environment,
    /// The baseline file, from the project's root.
    #[serde(default = "default_baseline")]
    pub baseline: PathBuf,
    /// Rounds per scenario while the baseline records none.
    #[serde(default = "default_rounds")]
    pub rounds: u64,
    /// The run's seed, from which each round's own is made.
    #[serde(default)]
    pub seed: u32,
}

fn default_baseline() -> PathBuf {
    "sim-baseline.toml".into()
}

fn default_rounds() -> u64 {
    10
}

/// The baseline file: the record the ratchet holds a plain run to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub rounds: u64,
    /// The run seed the record was measured with: under another, the same round numbers are other rounds.
    #[serde(default)]
    pub seed: u32,
    #[serde(default)]
    pub passed: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hunted: Vec<Hunted>,
}

/// A round the hunt found lost. Every plain run plays it; once recorded as passed, losing it again fails the run.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hunted {
    pub scenario: String,
    pub round: u64,
    #[serde(default)]
    pub passed: bool,
}

impl Baseline {
    /// The baseline at `path`, or `None` when there is no file yet.
    pub fn read(path: &Path) -> Result<Option<Baseline>> {
        if !path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let baseline: Baseline = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        if baseline.rounds == 0 || baseline.rounds > MAX_ROUND {
            bail!("{}: rounds must be from 1 to {MAX_ROUND}", path.display());
        }
        Ok(Some(baseline))
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let text = format!("{BASELINE_HEADER}{}", toml::to_string(self)?);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_whole(path, &text)
    }
}

/// How a run is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Ratchet,
    Every,
    Hunt,
}

/// A scenario's round.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RoundId {
    pub scenario: String,
    pub round: u64,
}

/// What a run asked for, from the command line.
#[derive(Debug, Clone)]
pub struct Options {
    /// The project's root (the folder with stagehand.toml).
    pub root: PathBuf,
    /// The run's evidence folder (default: `.lab/sim-<time>` in the root).
    pub evidence: Option<PathBuf>,
    /// Only the scenarios whose name holds this.
    pub only: Option<String>,
    pub rounds: Option<u64>,
    pub first: Option<u64>,
    pub hunt: Option<u64>,
    pub seed: Option<u32>,
    /// Settings handed to `play` as its third argument, KEY=VALUE.
    pub set: Vec<(String, String)>,
    pub record: bool,
    /// Another run's `sim.json` (or its evidence folder) to check every round against.
    pub compare: Option<PathBuf>,
    pub workers: Option<usize>,
    /// The game's folder, for the `pz` environment.
    pub game: Option<PathBuf>,
    /// Each worker's limit on VM instructions.
    pub instructions: Option<u64>,
    /// How long the run may wait for a heavy slot and memory.
    pub wait: Wait,
    pub deadline: Option<Duration>,
}

/// The rounds a run plays, and how they are judged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub mode: Mode,
    pub first: u64,
    pub rounds: u64,
    pub seed: u32,
    pub only: Option<String>,
    /// Rounds played besides the range: the hunted ones, on a plain run.
    pub extra: Vec<RoundId>,
    pub settings: Vec<(String, String)>,
}

impl Plan {
    pub fn new(section: &SimSection, baseline: Option<&Baseline>, o: &Options) -> Result<Plan> {
        let recorded = baseline.map(|b| b.rounds).unwrap_or(section.rounds);
        let recorded_seed = baseline.map(|b| b.seed).unwrap_or(section.seed);
        let seed = o.seed.unwrap_or(section.seed);
        let only = o.only.clone().filter(|s| !s.is_empty());
        let plan = if let Some(hunt) = o.hunt {
            if o.rounds.is_some() || o.first.is_some() {
                bail!("--hunt plays the rounds past the recorded ones; it takes no --rounds or --first");
            }
            Plan {
                mode: Mode::Hunt,
                first: recorded,
                rounds: hunt,
                seed,
                only,
                extra: Vec::new(),
                settings: o.set.clone(),
            }
        } else {
            let rounds = o.rounds.unwrap_or(recorded);
            let first = o.first.unwrap_or(0);
            let ratchet = rounds == recorded && first == 0 && seed == recorded_seed && o.set.is_empty();
            let extra = match baseline {
                Some(b) if ratchet => b
                    .hunted
                    .iter()
                    .filter(|h| only.as_deref().is_none_or(|f| h.scenario.contains(f)))
                    .map(|h| RoundId { scenario: h.scenario.clone(), round: h.round })
                    .collect(),
                _ => Vec::new(),
            };
            Plan {
                mode: if ratchet { Mode::Ratchet } else { Mode::Every },
                first,
                rounds,
                seed,
                only,
                extra,
                settings: o.set.clone(),
            }
        };
        if plan.rounds == 0 {
            bail!("a run plays at least one round");
        }
        let last =
            plan.extra.iter().map(|x| x.round).chain([plan.first.saturating_add(plan.rounds)]).max().unwrap_or(0);
        if last > MAX_ROUND {
            bail!("rounds reach {last}; the highest a run may reach is {MAX_ROUND}");
        }
        if o.record {
            match plan.mode {
                Mode::Ratchet => {}
                Mode::Hunt if plan.seed == section.seed && plan.settings.is_empty() => {}
                Mode::Hunt => bail!(
                    "--record keeps the hunt's rounds only from runs with the project's seed and no settings, since \
                     plain runs replay them that way"
                ),
                Mode::Every if first_zero_only_rounds(&plan, section) && plan.only.is_none() => {}
                Mode::Every => bail!(
                    "--record keeps the record of plain runs: rounds from 0 with the project's seed and no settings \
                     (and every scenario, when the rounds change)"
                ),
            }
        }
        Ok(plan)
    }

    /// The driver's `ARGS`.
    pub fn args(&self, module: &str) -> Vec<String> {
        let mut args = vec![
            format!("module={module}"),
            format!("first={}", self.first),
            format!("rounds={}", self.rounds),
            format!("seed={}", self.seed),
        ];
        if let Some(only) = &self.only {
            args.push(format!("only={only}"));
        }
        for x in &self.extra {
            args.push(format!("extra={}:{}", x.round, x.scenario));
        }
        for (k, v) in &self.settings {
            args.push(format!("set={k}={v}"));
        }
        args
    }

    fn regular(&self, round: u64) -> bool {
        round >= self.first && round < self.first.saturating_add(self.rounds)
    }

    fn keeps(&self, scenario: &str) -> bool {
        self.only.as_deref().is_none_or(|f| scenario.contains(f))
    }
}

fn first_zero_only_rounds(plan: &Plan, section: &SimSection) -> bool {
    plan.first == 0 && plan.seed == section.seed && plan.settings.is_empty()
}

/// A field of a result line: `%`, tab and line breaks as `%XX`.
pub fn escape(text: &str) -> String {
    text.replace('%', "%25").replace('\t', "%09").replace('\n', "%0A").replace('\r', "%0D")
}

pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let decoded = match rest.get(i + 1..i + 3) {
            Some("25") => Some('%'),
            Some("09") => Some('\t'),
            Some("0A") => Some('\n'),
            Some("0D") => Some('\r'),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[i + 3..];
            }
            None => {
                out.push('%');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Pass,
    Fail,
    /// `play` raised, or returned something that is not a result.
    Error,
}

/// One round as the driver reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Round {
    pub scenario: String,
    pub round: u64,
    pub outcome: Outcome,
    /// The seed the round's `ZombRand` was started from.
    pub seed: u64,
    pub ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metrics: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    pub worker: usize,
}

/// How a worker ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerEnd {
    pub index: usize,
    /// `ok`, `error` (the driver or the module raised outside a round), `limit` or `panic`.
    pub status: String,
    pub instructions: u64,
    pub wall_ms: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Everything the child reported, line by line.
#[derive(Debug, Default)]
pub struct Collected {
    pub environment: Option<String>,
    /// The module's scenarios, in its order.
    pub scenarios: Vec<String>,
    /// How many rounds each worker found to play.
    pub work: BTreeMap<usize, usize>,
    /// How many each played.
    pub done: BTreeMap<usize, usize>,
    pub rounds: Vec<Round>,
    pub workers: Vec<WorkerEnd>,
    /// Result lines that could not be read.
    pub malformed: Vec<String>,
    /// Each worker's first round played again once its other rounds were done.
    pub replays: Vec<Replay>,
    /// Why `sim.log` could not be written, if it could not.
    pub log_error: Option<String>,
}

/// A worker's first round, played again after the rest of its rounds: a round that goes another way then shows that
/// `play` keeps state from one round to the next.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Replay {
    pub scenario: String,
    pub round: u64,
    pub same: bool,
    /// How many rounds the worker played in between.
    pub after: u64,
    /// The first result and the second, as outcome, fingerprint and metrics.
    pub detail: String,
}

impl Collected {
    /// Take one line of the child's output (`<worker>\t<line>` or `lab\t<line>`); the round, if it reports one.
    pub fn take(&mut self, line: &str) -> Option<&Round> {
        let (source, rest) = line.split_once('\t')?;
        let mut parts = rest.split('\t');
        let tag = parts.next()?;
        if !tag.starts_with("STAGEHAND-") {
            return None;
        }
        let f: Vec<&str> = parts.collect();
        let worker = source.parse::<usize>().ok();
        let ok = match (worker, tag, f.as_slice()) {
            (None, "STAGEHAND-ENVIRONMENT", [text]) if source == "lab" => {
                self.environment = Some(unescape(text));
                true
            }
            (None, "STAGEHAND-WORKER", [index, status, instructions, wall_ms, error]) if source == "lab" => {
                match (index.parse(), instructions.parse(), wall_ms.parse()) {
                    (Ok(index), Ok(instructions), Ok(wall_ms)) => {
                        self.workers.push(WorkerEnd {
                            index,
                            status: (*status).to_string(),
                            instructions,
                            wall_ms,
                            error: unescape(error),
                        });
                        true
                    }
                    _ => false,
                }
            }
            (Some(_), "STAGEHAND-SCENARIO", [name]) => {
                self.scenarios.push(unescape(name));
                true
            }
            (Some(w), "STAGEHAND-WORK", [n]) => n.parse().map(|n| self.work.insert(w, n)).is_ok(),
            (Some(w), "STAGEHAND-DONE", [n]) => n.parse().map(|n| self.done.insert(w, n)).is_ok(),
            (Some(_), "STAGEHAND-REPLAY", [name, round, verdict, after, detail]) => {
                match (round.parse(), after.parse(), *verdict) {
                    (Ok(round), Ok(after), "same" | "differs") => {
                        self.replays.push(Replay {
                            scenario: unescape(name),
                            round,
                            same: *verdict == "same",
                            after,
                            detail: unescape(detail),
                        });
                        true
                    }
                    _ => false,
                }
            }
            (Some(w), "STAGEHAND-ROUND", [name, round, outcome, seed, ms, fingerprint, metrics, note]) => {
                match parse_round(w, name, round, outcome, seed, ms, fingerprint, metrics, note) {
                    Some(r) => {
                        self.rounds.push(r);
                        return self.rounds.last();
                    }
                    None => false,
                }
            }
            _ => false,
        };
        if !ok {
            self.malformed.push(line.to_string());
        }
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_round(
    worker: usize,
    name: &str,
    round: &str,
    outcome: &str,
    seed: &str,
    ms: &str,
    fingerprint: &str,
    metrics: &str,
    note: &str,
) -> Option<Round> {
    let outcome = match outcome {
        "pass" => Outcome::Pass,
        "fail" => Outcome::Fail,
        "error" => Outcome::Error,
        _ => return None,
    };
    let mut parsed = BTreeMap::new();
    let metrics = unescape(metrics);
    for pair in metrics.split(';').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=')?;
        parsed.insert(k.to_string(), v.parse::<f64>().ok()?);
    }
    let fingerprint = unescape(fingerprint);
    Some(Round {
        scenario: unescape(name),
        round: round.parse().ok()?,
        outcome,
        seed: seed.parse().ok()?,
        ms: ms.parse().ok()?,
        fingerprint: (!fingerprint.is_empty()).then_some(fingerprint),
        metrics: parsed,
        note: unescape(note),
        worker,
    })
}

/// A scenario's fingerprint: a hash of its rounds' own, in round order, when every round gave one.
pub fn scenario_fingerprint(rounds: &[&Round]) -> Option<String> {
    let mut hasher = Sha256::new();
    for r in rounds {
        hasher.update(format!("{}\t{}\n", r.round, r.fingerprint.as_deref()?));
    }
    if rounds.is_empty() {
        return None;
    }
    let digest = hasher.finalize();
    Some(digest.iter().take(8).map(|b| format!("{b:02x}")).collect())
}

/// One scenario's tally.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioTally {
    pub name: String,
    pub played: u64,
    pub passed: u64,
    pub errors: u64,
    pub ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<u64>,
}

/// A run's whole result, written as `sim.json`: what `--compare` reads back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimRecord {
    pub module: String,
    /// `pz` or `kahlua2`.
    pub environment: Environment,
    /// What the child said of the environment it built (for `pz`, the install and its `stdlib.lua`).
    #[serde(default)]
    pub environment_detail: String,
    pub plan: Plan,
    pub workers: Vec<WorkerEnd>,
    pub scenarios: Vec<ScenarioTally>,
    pub rounds: Vec<Round>,
}

impl SimRecord {
    /// A run's record, from its `sim.json` or the evidence folder that holds it.
    pub fn read(path: &Path) -> Result<SimRecord> {
        let file = if path.is_dir() { path.join("sim.json") } else { path.to_path_buf() };
        let text = std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", file.display()))
    }
}

/// The checks a run ends in, the scoreboard, and the rounds the hunt found lost.
#[derive(Debug, Default)]
pub struct Judged {
    pub checks: Vec<Check>,
    pub summary: Vec<String>,
    /// Whether every round planned was played by workers that all ended by themselves.
    pub complete: bool,
    pub lost: Vec<RoundId>,
    pub tallies: Vec<ScenarioTally>,
}

fn listed<T: AsRef<str>>(items: &[T], most: usize) -> String {
    let mut text = items.iter().take(most).map(|s| s.as_ref().to_string()).collect::<Vec<_>>().join(", ");
    if items.len() > most {
        text.push_str(&format!(" and {} more", items.len() - most));
    }
    text
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

fn check(name: impl Into<String>, status: Status, detail: impl Into<String>, seconds: f64, log: &Path) -> Check {
    Check { name: name.into(), status, detail: detail.into(), seconds, log: Some(log.to_path_buf()) }
}

/// Judge what the child reported against the plan and the record.
pub fn judge(plan: &Plan, baseline: Option<&Baseline>, c: &Collected, seconds: f64, log: &Path) -> Judged {
    let mut judged = Judged::default();
    let mut problems = Vec::new();
    for w in &c.workers {
        if w.status != "ok" {
            problems.push(format!("worker {} ended with {}: {}", w.index, w.status, first_line(&w.error)));
        }
    }
    if c.workers.is_empty() {
        problems.push("no worker reported how it ended".to_string());
    }
    let counts: BTreeSet<usize> = c.work.values().copied().collect();
    if counts.len() > 1 {
        problems.push(format!("the workers found different numbers of rounds to play: {counts:?}"));
    }
    let mut seen: HashMap<(&str, u64), &Round> = HashMap::new();
    for r in &c.rounds {
        if seen.insert((r.scenario.as_str(), r.round), r).is_some() {
            problems.push(format!("{} round {} was played twice", r.scenario, r.round));
        }
    }
    if let Some(&expected) = counts.iter().max()
        && seen.len() < expected
    {
        problems.push(format!("{} of {expected} rounds were played", seen.len()));
    }
    if problems.is_empty() && counts.iter().all(|&n| n == 0) {
        problems.push(if c.scenarios.is_empty() {
            "the module lists no scenarios".to_string()
        } else {
            "no rounds to play (no scenario's name holds the --only text)".to_string()
        });
    }
    for r in c.replays.iter().filter(|r| !r.same) {
        problems.push(format!(
            "{} round {} went another way when its worker played it again after {} other rounds, so play keeps state \
             from one round to the next ({})",
            r.scenario, r.round, r.after, r.detail
        ));
    }
    for m in &c.malformed {
        problems.push(format!("an unreadable result line: {m}"));
    }
    if let Some(e) = &c.log_error {
        problems.push(format!("sim.log could not be written: {e}"));
    }
    judged.complete = problems.is_empty();
    let instructions: u64 = c.workers.iter().map(|w| w.instructions).sum();
    judged.checks.push(check(
        "workers",
        if problems.is_empty() { Status::Passed } else { Status::Failed },
        if problems.is_empty() {
            format!("{} worker(s) played {} rounds in {instructions} instructions", c.workers.len(), seen.len())
        } else {
            listed(&problems, 5)
        },
        seconds,
        log,
    ));

    let recorded = |name: &str| baseline.and_then(|b| b.passed.get(name).copied());
    let (mut above, mut below) = (Vec::new(), Vec::new());
    let (mut passed_all, mut played_all, mut errors_all) = (0u64, 0u64, 0u64);
    let mut metrics: BTreeMap<String, f64> = BTreeMap::new();
    for name in c.scenarios.iter().filter(|n| plan.keeps(n)) {
        let mut regular: Vec<&Round> =
            c.rounds.iter().filter(|r| &r.scenario == name && plan.regular(r.round)).collect();
        regular.sort_by_key(|r| r.round);
        regular.dedup_by_key(|r| r.round);
        let played = regular.len() as u64;
        let passed = regular.iter().filter(|r| r.outcome == Outcome::Pass).count() as u64;
        let raised: Vec<&&Round> = regular.iter().filter(|r| r.outcome == Outcome::Error).collect();
        let lost: Vec<String> =
            regular.iter().filter(|r| r.outcome != Outcome::Pass).map(|r| r.round.to_string()).collect();
        let ms: f64 = regular.iter().map(|r| r.ms).sum();
        for r in &regular {
            for (k, v) in &r.metrics {
                *metrics.entry(k.clone()).or_default() += v;
            }
        }
        passed_all += passed;
        played_all += played;
        errors_all += raised.len() as u64;
        let fingerprint = if played == plan.rounds { scenario_fingerprint(&regular) } else { None };
        let mut detail = format!("{passed}/{} passed", plan.rounds);
        let floor = match plan.mode {
            Mode::Ratchet => Some(recorded(name).unwrap_or(plan.rounds)),
            _ => None,
        };
        if let Some(floor) = floor {
            detail.push_str(&format!(", recorded {floor}"));
            if played == plan.rounds && passed > floor {
                detail.push_str(" (above the record: `stagehand sim --record` keeps it)");
                above.push(format!("{name} ({passed}, recorded {floor})"));
            } else if passed < floor {
                below.push(format!("{name} ({passed}, recorded {floor})"));
            }
        }
        if played < plan.rounds {
            detail.push_str(&format!("; only {played} of {} rounds were played", plan.rounds));
        }
        if !lost.is_empty() {
            detail.push_str(&format!("; lost round {}", listed(&lost, 10)));
        }
        if let Some(r) = raised.first() {
            detail.push_str(&format!("; round {} raised: {}", r.round, first_line(&r.note)));
        }
        if let Some(fp) = &fingerprint {
            detail.push_str(&format!("; fingerprint {fp}"));
        }
        let status = match plan.mode {
            Mode::Hunt => None,
            _ if played < plan.rounds => Some(Status::Failed),
            // A round that raised is a defect in the module, never a round lost: no record makes up for it.
            _ if !raised.is_empty() => Some(Status::Failed),
            Mode::Ratchet if passed < floor.unwrap_or(plan.rounds) => Some(Status::Failed),
            Mode::Every if passed < played => Some(Status::Failed),
            _ => Some(Status::Passed),
        };
        if plan.mode == Mode::Hunt {
            for r in regular.iter().filter(|r| r.outcome != Outcome::Pass) {
                judged.lost.push(RoundId { scenario: name.clone(), round: r.round });
            }
        }
        if let Some(status) = status {
            judged.checks.push(check(name.clone(), status, detail, ms / 1000.0, log));
        }
        judged.tallies.push(ScenarioTally {
            name: name.clone(),
            played,
            passed,
            errors: raised.len() as u64,
            ms,
            fingerprint,
            recorded: floor,
        });
    }

    if plan.mode == Mode::Hunt {
        let lost: Vec<String> = judged.lost.iter().map(|x| format!("{} round {}", x.scenario, x.round)).collect();
        judged.checks.push(check(
            "hunt",
            Status::Passed,
            format!(
                "{} of {played_all} rounds from round {} lost{}{}",
                lost.len(),
                plan.first,
                if lost.is_empty() { String::new() } else { format!(": {}", listed(&lost, 10)) },
                if errors_all > 0 { format!(" ({errors_all} raised)") } else { String::new() }
            ),
            seconds,
            log,
        ));
        judged.summary.push(format!(
            "sim: hunt: {} of {played_all} new rounds lost (from round {})",
            judged.lost.len(),
            plan.first
        ));
    }

    if plan.mode == Mode::Ratchet
        && let Some(b) = baseline
    {
        let known: BTreeSet<&str> = c.scenarios.iter().map(String::as_str).collect();
        let (mut kept, mut played, mut again, mut now, mut missing) = (0, 0, Vec::new(), Vec::new(), Vec::new());
        let asked = |h: &&Hunted| plan.extra.iter().any(|x| x.scenario == h.scenario && x.round == h.round);
        for h in b.hunted.iter().filter(asked).filter(|h| known.contains(h.scenario.as_str())) {
            let label = format!("{} round {}", h.scenario, h.round);
            match seen.get(&(h.scenario.as_str(), h.round)) {
                None => missing.push(label),
                Some(r) => {
                    played += 1;
                    let pass = r.outcome == Outcome::Pass;
                    if pass {
                        kept += 1;
                    }
                    if h.passed && !pass {
                        again.push(label);
                    } else if !h.passed && pass {
                        now.push(label);
                    }
                }
            }
        }
        if played > 0 || !missing.is_empty() {
            let mut detail = format!("{kept}/{played} passed");
            if !again.is_empty() {
                detail.push_str(&format!("; lost again, recorded as passed: {}", listed(&again, 10)));
            }
            if !now.is_empty() {
                detail.push_str(&format!("; now passed (`stagehand sim --record` keeps it): {}", listed(&now, 10)));
            }
            if !missing.is_empty() {
                detail.push_str(&format!("; not played: {}", listed(&missing, 10)));
            }
            let status = if again.is_empty() && missing.is_empty() { Status::Passed } else { Status::Failed };
            judged.checks.push(check("hunted rounds", status, detail, 0.0, log));
        }
        if plan.only.is_none() && judged.complete {
            let mut stale: BTreeSet<String> =
                b.passed.keys().filter(|n| !known.contains(n.as_str())).cloned().collect();
            stale.extend(b.hunted.iter().filter(|h| !known.contains(h.scenario.as_str())).map(|h| h.scenario.clone()));
            if !stale.is_empty() {
                let stale: Vec<String> = stale.into_iter().collect();
                judged.checks.push(check(
                    "baseline",
                    Status::Failed,
                    format!(
                        "recorded, but the module has no such scenario: {} (`stagehand sim --record` records anew)",
                        listed(&stale, 10)
                    ),
                    0.0,
                    log,
                ));
            }
        }
    }

    if plan.mode != Mode::Hunt {
        judged.summary.push(format!(
            "sim: {passed_all}/{played_all} rounds passed in {} ({}){}",
            plural(judged.tallies.len(), "scenario", "scenarios"),
            match plan.mode {
                Mode::Ratchet => "held to the record",
                _ => "every round must pass",
            },
            if errors_all > 0 { format!("; {errors_all} raised") } else { String::new() }
        ));
    }
    if !metrics.is_empty() {
        let shown: Vec<String> = metrics.iter().map(|(k, v)| format!("{k}={}", number(*v))).collect();
        judged.summary.push(format!("sim: metrics summed over the rounds: {}", shown.join(" ")));
    }
    if !above.is_empty() {
        judged.summary.push(format!("sim: above the record: {}", listed(&above, 20)));
    }
    if !below.is_empty() {
        judged.summary.push(format!("sim: below the record: {}", listed(&below, 20)));
    }
    judged
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A number as short as it can be written without losing what it says.
fn number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{v:.0}") } else { format!("{v:.3}") }
}

/// The baseline a run's measurements make, and what changed from the one before.
pub fn record(
    plan: &Plan,
    baseline: Option<&Baseline>,
    c: &Collected,
    judged: &Judged,
) -> Result<(Baseline, Vec<String>)> {
    if !judged.complete {
        bail!("not recorded: the run did not play every round it planned");
    }
    // A hunt plays the rounds past the record's, so a first record from one keeps the rounds it started past.
    let rounds = if plan.mode == Mode::Hunt { plan.first } else { plan.rounds };
    let mut next = baseline.cloned().unwrap_or(Baseline { rounds, seed: plan.seed, ..Default::default() });
    let mut changes = Vec::new();
    if next.seed != plan.seed {
        changes.push(format!("seed {} -> {}: what was recorded under the old seed was dropped", next.seed, plan.seed));
        next.seed = plan.seed;
        next.passed.clear();
        next.hunted.clear();
    }
    let known: BTreeSet<&str> = c.scenarios.iter().map(String::as_str).collect();
    match plan.mode {
        Mode::Hunt => {
            for x in &judged.lost {
                if !next.hunted.iter().any(|h| h.scenario == x.scenario && h.round == x.round) {
                    next.hunted.push(Hunted { scenario: x.scenario.clone(), round: x.round, passed: false });
                    changes.push(format!("hunted {} round {}", x.scenario, x.round));
                }
            }
        }
        Mode::Ratchet | Mode::Every => {
            if next.rounds != plan.rounds {
                changes.push(format!("rounds {} -> {}", next.rounds, plan.rounds));
                next.rounds = plan.rounds;
                next.passed.clear();
            }
            if plan.only.is_none() {
                let gone: Vec<String> = next.passed.keys().filter(|n| !known.contains(n.as_str())).cloned().collect();
                for name in gone {
                    next.passed.remove(&name);
                    changes.push(format!("{name}: no longer in the module, dropped"));
                }
                next.hunted.retain(|h| {
                    let keep = known.contains(h.scenario.as_str());
                    if !keep {
                        changes
                            .push(format!("hunted {} round {}: no longer in the module, dropped", h.scenario, h.round));
                    }
                    keep
                });
            }
            for t in &judged.tallies {
                let before = next.passed.insert(t.name.clone(), t.passed);
                if before != Some(t.passed) {
                    changes.push(match before {
                        Some(b) if b > t.passed => format!("{}: {b} -> {} (lowered)", t.name, t.passed),
                        Some(b) => format!("{}: {b} -> {}", t.name, t.passed),
                        None => format!("{}: {}", t.name, t.passed),
                    });
                }
            }
            for h in next.hunted.iter_mut() {
                if let Some(r) = c.rounds.iter().find(|r| r.scenario == h.scenario && r.round == h.round) {
                    let pass = r.outcome == Outcome::Pass;
                    if pass != h.passed {
                        changes.push(format!(
                            "hunted {} round {}: {}",
                            h.scenario,
                            h.round,
                            if pass { "now passed" } else { "lost again" }
                        ));
                        h.passed = pass;
                    }
                }
            }
        }
    }
    next.hunted.sort();
    Ok((next, changes))
}

/// Every round this run and another both played: the same outcome, fingerprint and metrics.
pub fn compare(this: &SimRecord, other: &SimRecord, log: &Path) -> Check {
    let theirs: HashMap<(&str, u64), &Round> =
        other.rounds.iter().map(|r| ((r.scenario.as_str(), r.round), r)).collect();
    let mut differing: BTreeMap<&str, (u64, String)> = BTreeMap::new();
    let (mut compared, mut unmatched) = (0usize, 0usize);
    let mut mine: Vec<&Round> = this.rounds.iter().collect();
    mine.sort_by(|a, b| (a.scenario.as_str(), a.round).cmp(&(b.scenario.as_str(), b.round)));
    for r in mine {
        let Some(t) = theirs.get(&(r.scenario.as_str(), r.round)) else {
            unmatched += 1;
            continue;
        };
        compared += 1;
        let why = if r.outcome != t.outcome {
            Some(format!("{:?} against {:?}", r.outcome, t.outcome).to_lowercase())
        } else if r.fingerprint != t.fingerprint {
            Some(format!(
                "fingerprint {} against {}",
                r.fingerprint.as_deref().unwrap_or("none"),
                t.fingerprint.as_deref().unwrap_or("none")
            ))
        } else if r.metrics != t.metrics {
            let key = r
                .metrics
                .keys()
                .chain(t.metrics.keys())
                .find(|k| r.metrics.get(*k) != t.metrics.get(*k))
                .cloned()
                .unwrap_or_default();
            Some(format!(
                "{key} {} against {}",
                r.metrics.get(&key).map(|v| number(*v)).unwrap_or_else(|| "none".into()),
                t.metrics.get(&key).map(|v| number(*v)).unwrap_or_else(|| "none".into())
            ))
        } else {
            None
        };
        if let Some(why) = why {
            differing.entry(r.scenario.as_str()).or_insert((r.round, why));
        }
    }
    unmatched += theirs.len().saturating_sub(compared);
    let differ: Vec<String> =
        differing.iter().map(|(name, (round, why))| format!("{name} (first at round {round}: {why})")).collect();
    let status = if compared > 0 && differ.is_empty() { Status::Passed } else { Status::Failed };
    let mut detail = format!(
        "{compared} rounds compared with a {} run ({})",
        other.environment,
        if differ.is_empty() {
            "all the same".to_string()
        } else {
            plural(differ.len(), "scenario differs", "scenarios differ")
        }
    );
    if compared == 0 {
        detail = "no round was played by both runs".to_string();
    }
    if !differ.is_empty() {
        detail.push_str(&format!(": {}", listed(&differ, 10)));
    }
    if unmatched > 0 {
        detail.push_str(&format!("; {unmatched} rounds played by only one of them"));
    }
    if this.plan.seed != other.plan.seed {
        detail.push_str(&format!("; the runs' seeds differ ({} and {})", this.plan.seed, other.plan.seed));
    }
    if this.plan.settings != other.plan.settings {
        detail.push_str("; the runs' settings differ");
    }
    check("compare", status, detail, 0.0, log)
}

/// How a run ended: its folder, its report, the scoreboard and what `--record` changed.
#[derive(Debug)]
pub struct Finished {
    pub dir: PathBuf,
    pub report: Report,
    pub summary: Vec<String>,
    pub recorded: Option<(PathBuf, Vec<String>)>,
    /// Whether the guard stopped it because the lab was interrupted.
    pub interrupted: bool,
}

/// Play a simulation as `o` asks: `worker` is the command that starts the child (`stagehand sim-worker`), which
/// is given `--spec <file>`. `note` hears why the run waits for its turn.
pub fn run(o: &Options, config: &Config, worker: Command, note: impl FnMut(&str)) -> Result<Finished> {
    let project = Project::read(&o.root)?;
    let Some(section) = project.sim else {
        bail!("{} has no [sim] section", o.root.join("stagehand.toml").display());
    };
    let baseline_path = o.root.join(&section.baseline);
    let baseline = Baseline::read(&baseline_path)?;
    let plan = Plan::new(&section, baseline.as_ref(), o)?;
    let other = o.compare.as_deref().map(SimRecord::read).transpose()?;
    let dir = evidence_dir(o)?;
    let log = dir.join("sim.log");
    let mut report = Report::new();
    let finish = |report: Report, summary: Vec<String>, interrupted: bool| -> Result<Finished> {
        report.write(&dir)?;
        Ok(Finished { dir: dir.clone(), report, summary, recorded: None, interrupted })
    };
    let not_run = |mut report: Report, why: String| -> Result<Finished> {
        report.checks.push(check("simulation", Status::NotRun, why, 0.0, &log));
        finish(report, Vec::new(), false)
    };

    let game = match section.environment {
        Environment::Kahlua2 => None,
        Environment::Pz => match game_dir(o.game.as_deref()) {
            Ok(dir) => Some(dir),
            Err(e) => return not_run(report, format!("the pz environment needs the game's install: {e:#}")),
        },
    };
    let mut roots = Vec::new();
    for root in &section.roots {
        let path = o.root.join(root);
        let path = path.canonicalize().with_context(|| format!("[sim] roots: {}", path.display()))?;
        roots.push(path);
    }
    let limits = Limits::from_config(config)?;
    let workers = o.workers.unwrap_or_else(|| {
        if limits.cores.is_empty() {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
        } else {
            limits.cores.len()
        }
    });
    let spec = worker::WorkerSpec {
        environment: section.environment,
        game_dir: game,
        roots,
        args: plan.args(&section.module),
        workers: workers.max(1),
        instructions: o.instructions,
        memory_per_worker: limits
            .run_max_gib
            .map(|gib| (gib * 0.8 / workers.max(1) as f64 * 1024.0 * 1024.0 * 1024.0) as usize),
    };
    let spec_path = dir.join("spec.json");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec)? + "\n")?;

    let wait = o.wait;
    let held = match machine::start_heavy(config, "stagehand sim", wait, note)? {
        Ok(held) => held,
        Err(why) => return not_run(report, why.reason),
    };
    // Timed from here: the wait for a slot and memory is the machine's, not the run's.
    let started = Instant::now();
    let mut command = worker;
    command.arg("--spec").arg(&spec_path);
    let (mut prepared, enforcement) = guard::prepare(&command, &limits);
    let stderr = std::fs::File::create(dir.join("worker-stderr.log"))?;
    prepared.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(stderr);
    eprintln!(
        "stagehand: sim: {} worker(s) in {} under {enforcement}; evidence in {}",
        spec.workers,
        section.environment,
        dir.display()
    );
    let mut guarded = guard::Guarded::spawn(prepared, enforcement, &limits)?;
    let stdout = guarded.take_stdout().context("the simulation's output was not piped")?;
    let reader = {
        let (log, plan) = (log.clone(), plan.clone());
        std::thread::spawn(move || read_output(stdout, &log, &plan))
    };
    let outcome = guarded.watch(o.deadline)?;
    drop(held);
    let collected = reader.join().map_err(|_| anyhow::anyhow!("the output reader panicked"))??;
    let seconds = started.elapsed().as_secs_f64();
    let environment_detail = collected.environment.clone().unwrap_or_default();

    if let machine::Outcome::Stopped { stop, .. } = &outcome {
        report.checks.push(check(
            "simulation",
            Status::Stopped,
            format!("{stop} ({} rounds played)", collected.rounds.len()),
            seconds,
            &log,
        ));
        let run_record = SimRecord {
            module: section.module.clone(),
            environment: section.environment,
            environment_detail,
            plan,
            workers: collected.workers.clone(),
            scenarios: Vec::new(),
            rounds: collected.rounds.clone(),
        };
        write_whole(&dir.join("sim.json"), &(serde_json::to_string_pretty(&run_record)? + "\n"))?;
        return finish(report, Vec::new(), *stop == machine::Stop::Interrupted);
    }

    if collected.workers.is_empty()
        && let machine::Outcome::Exited(status) = &outcome
        && !status.success()
    {
        // The environment could not be built (the install's stdlib.lua, say): not the module's failure.
        let stderr = std::fs::read_to_string(dir.join("worker-stderr.log")).unwrap_or_default();
        let tail: Vec<&str> = stderr.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect();
        report.checks.push(check(
            "simulation",
            Status::NotRun,
            format!(
                "its process ended with status {} before any worker ran: {}",
                guard::exit_code(status),
                tail.join(" / ")
            ),
            seconds,
            &dir.join("worker-stderr.log"),
        ));
        return finish(report, Vec::new(), false);
    }
    let mut judged = judge(&plan, baseline.as_ref(), &collected, seconds, &log);
    // A run that records is then held to the record it wrote, and its report says what changed.
    let mut recorded = None;
    let mut record_check = None;
    if o.record {
        match record(&plan, baseline.as_ref(), &collected, &judged) {
            Ok((next, changes)) => {
                next.write(&baseline_path)?;
                if plan.mode != Mode::Hunt {
                    let played: BTreeSet<(&str, u64)> =
                        collected.rounds.iter().map(|r| (r.scenario.as_str(), r.round)).collect();
                    let held = Plan {
                        mode: Mode::Ratchet,
                        extra: next
                            .hunted
                            .iter()
                            .filter(|h| played.contains(&(h.scenario.as_str(), h.round)))
                            .map(|h| RoundId { scenario: h.scenario.clone(), round: h.round })
                            .collect(),
                        ..plan.clone()
                    };
                    judged = judge(&held, Some(&next), &collected, seconds, &log);
                }
                let detail = if changes.is_empty() {
                    "the record already held what this run measured".to_string()
                } else {
                    changes.join("; ")
                };
                record_check = Some(check("record", Status::Passed, detail, 0.0, &baseline_path));
                recorded = Some((baseline_path.clone(), changes));
            }
            Err(e) => record_check = Some(check("record", Status::Failed, format!("{e:#}"), 0.0, &baseline_path)),
        }
    }
    report.checks.extend(judged.checks.iter().cloned());
    report.checks.extend(record_check);
    let mut rounds = collected.rounds.clone();
    let order: HashMap<&str, usize> = collected.scenarios.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    rounds.sort_by_key(|r| (order.get(r.scenario.as_str()).copied().unwrap_or(usize::MAX), r.round));
    let run_record = SimRecord {
        module: section.module.clone(),
        environment: section.environment,
        environment_detail,
        plan: plan.clone(),
        workers: collected.workers.clone(),
        scenarios: judged.tallies.clone(),
        rounds,
    };
    if let Some(other) = &other {
        report.checks.push(compare(&run_record, other, &log));
    }
    write_whole(&dir.join("sim.json"), &(serde_json::to_string_pretty(&run_record)? + "\n"))?;
    let mut finished = finish(report, judged.summary, false)?;
    finished.recorded = recorded;
    Ok(finished)
}

/// The install the `pz` environment is built from: only its `stdlib.lua` is read, so no JVM is needed.
fn game_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    let holds = |dir: &Path| dir.join("stdlib.lua").is_file();
    if let Some(dir) = explicit {
        return [dir.to_path_buf(), dir.join("projectzomboid")]
            .into_iter()
            .find(|d| holds(d))
            .with_context(|| format!("{} holds no stdlib.lua", dir.display()));
    }
    if let Ok(game) = crate::game::find(None)
        && holds(&game.dir)
    {
        return Ok(game.dir);
    }
    kahlua_pz::find_game_dir().context("no install found: give --game or set PZ_GAME_DIR")
}

/// The run's evidence folder, made by this run alone: creating it fails if it exists, so two runs never share one.
fn evidence_dir(o: &Options) -> Result<PathBuf> {
    let make = |dir: &Path| -> std::io::Result<()> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(dir)
    };
    if let Some(dir) = &o.evidence {
        return match make(dir) {
            Ok(()) => Ok(dir.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!("{} already exists; give each run a folder of its own", dir.display())
            }
            Err(e) => Err(e).with_context(|| format!("create {}", dir.display())),
        };
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let base = o.root.join(".lab").join(format!("sim-{secs}"));
    for n in 1.. {
        let dir = if n == 1 { base.clone() } else { PathBuf::from(format!("{}-{n}", base.display())) };
        match make(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", dir.display())),
        }
    }
    unreachable!("the folders to try never run out")
}

/// Read the child's output as it comes: every line into `sim.log`, the results into what is collected, and a word on
/// each scenario as its rounds are all in.
fn read_output(stdout: std::process::ChildStdout, log: &Path, plan: &Plan) -> Result<Collected> {
    let mut file = LineWriter::new(std::fs::File::create(log).with_context(|| format!("create {}", log.display()))?);
    let mut collected = Collected::default();
    let mut tally: HashMap<String, (u64, u64)> = HashMap::new();
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    let mut said = Instant::now();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end_matches(['\n', '\r']);
        // A log that cannot be written is the run's problem to report, not a reason to stop reading its results.
        if collected.log_error.is_none()
            && let Err(e) = writeln!(file, "{line}")
        {
            collected.log_error = Some(e.to_string());
        }
        if let Some(r) = collected.take(line)
            && plan.regular(r.round)
        {
            let entry = tally.entry(r.scenario.clone()).or_default();
            entry.0 += 1;
            if r.outcome == Outcome::Pass {
                entry.1 += 1;
            }
            if entry.0 == plan.rounds {
                eprintln!("stagehand: sim: {}: {}/{} passed", r.scenario, entry.1, plan.rounds);
            }
        }
        if said.elapsed() >= Duration::from_secs(30) {
            let expected = collected.work.values().max().copied().unwrap_or(0);
            eprintln!("stagehand: sim: {} of {expected} rounds played", collected.rounds.len());
            said = Instant::now();
        }
    }
    if let Err(e) = file.flush()
        && collected.log_error.is_none()
    {
        collected.log_error = Some(e.to_string());
    }
    Ok(collected)
}

fn write_whole(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests;
