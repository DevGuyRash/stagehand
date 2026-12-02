//! Bounded coordinate search over a mod's decision constants using its hermetic simulation.
mod constants;

use crate::machine::{Config, Wait, guard};
use crate::package::Project;
use crate::sim::{self, Baseline, Outcome, RoundId, SimRecord};
use crate::verify::{Report, Status};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

type Values = BTreeMap<String, f64>;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    pub min: f64,
    pub max: f64,
    pub step: Option<f64>,
    pub factor: Option<f64>,
}

impl Parameter {
    fn validate(&self, key: &str, value: f64) -> Result<()> {
        ensure!(
            self.min.is_finite()
                && self.max.is_finite()
                && self.min < self.max
                && (self.min..=self.max).contains(&value),
            "{key}: expected finite ordered bounds containing {value}"
        );
        let valid = match (self.step, self.factor) {
            (Some(s), None) => s.is_finite() && s > 0.0,
            (None, Some(f)) => f.is_finite() && f > 1.0 && self.min > 0.0,
            _ => false,
        };
        ensure!(valid, "{key}: declare a positive step, or a factor > 1 over a positive range");
        Ok(())
    }

    fn neighbors(&self, v: f64) -> impl Iterator<Item = f64> {
        let pair = match self.step {
            Some(s) => [v - s, v + s],
            None => {
                let f = self.factor.expect("validated factor");
                [v / f, v * f]
            }
        };
        pair.into_iter().map(|n| tidy(n).clamp(self.min, self.max)).filter(move |&n| n != v)
    }
}

/// Trims the binary noise that repeated steps and factors leave (0.1 + 0.1 + 0.1 is 0.30000000000000004) to
/// twelve significant digits, so the mod's file gets the value the steps meant.
fn tidy(v: f64) -> f64 {
    format!("{v:.11e}").parse().unwrap_or(v)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Maximize,
    Minimize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TuneSection {
    pub file: PathBuf,
    pub parameters: BTreeMap<String, Parameter>,
    /// Sum this metric over all rounds. Without one, count passing rounds.
    pub metric: Option<String>,
    #[serde(default)]
    pub direction: Direction,
    /// The least improvement in the total that counts, on the training block and on the held-out one. Ties
    /// always lose.
    #[serde(default)]
    pub margin: f64,
    pub train_rounds: u64,
    pub validation_rounds: u64,
    pub passes: usize,
}

impl TuneSection {
    fn better(&self, candidate: f64, incumbent: f64) -> bool {
        let gain = match self.direction {
            Direction::Maximize => candidate - incumbent,
            Direction::Minimize => incumbent - candidate,
        };
        gain > 0.0 && gain >= self.margin
    }

    /// Whether one score beats another in the search's direction.
    fn beats(&self, a: f64, b: f64) -> bool {
        match self.direction {
            Direction::Maximize => a > b,
            Direction::Minimize => a < b,
        }
    }

    /// Each round's score in a block, by scenario and round: its metric, or 1 for a pass. Rounds outside the
    /// block (hunted rounds a run on the record's own seed adds) are not the block's.
    fn scores(&self, record: &SimRecord, first: u64, rounds: u64) -> Result<Scores> {
        let mut out = Scores::new();
        for r in record.rounds.iter().filter(|r| (first..first + rounds).contains(&r.round)) {
            let score = match &self.metric {
                Some(key) => *r
                    .metrics
                    .get(key)
                    .with_context(|| format!("{} round {} lacks metric {key}", r.scenario, r.round))?,
                None => f64::from(r.outcome == Outcome::Pass),
            };
            ensure!(score.is_finite(), "{} round {}: its score is not finite", r.scenario, r.round);
            out.insert((r.scenario.clone(), r.round), score);
        }
        Ok(out)
    }
}

type Scores = BTreeMap<(String, u64), f64>;

fn total(scores: &Scores) -> Result<f64> {
    let total: f64 = scores.values().sum();
    ensure!(total.is_finite(), "score total exceeds finite range");
    Ok(total)
}

/// The chance that values no better than the starting ones win at least `wins` of the `wins + losses` rounds where
/// the two differ, each such round going either way alike: the binomial tail at one half (the sign test).
fn sign_chance(wins: usize, losses: usize) -> f64 {
    let n = wins + losses;
    if wins == 0 {
        return 1.0;
    }
    // ln (C(n, j) / 2^n), from j = 0 up.
    let mut ln = n as f64 * 0.5_f64.ln();
    let mut tail = 0.0;
    for j in 0..=n {
        if j >= wins {
            tail += ln.exp();
        }
        if j < n {
            ln += ((n - j) as f64 / (j + 1) as f64).ln();
        }
    }
    tail.min(1.0)
}

/// What a candidate loses that the starting values keep, in plain runs of the project's record: a round that
/// raises at all, a check of the run that fails where the starting values' passes (a worker over its limit, a
/// round played again that went another way, a hunted round not played), fewer passed rounds in a scenario, or a
/// hunted round the starting values pass.
fn losses(candidate: &(SimRecord, Report), initial: &(SimRecord, Report)) -> Vec<String> {
    let ((candidate, mine), (initial, theirs)) = (candidate, initial);
    let mut out: Vec<String> = candidate
        .rounds
        .iter()
        .filter(|r| r.outcome == Outcome::Error)
        .map(|r| format!("{} round {} raised", r.scenario, r.round))
        .collect();
    let mut named = BTreeSet::new();
    for check in mine.checks.iter().filter(|c| c.status != Status::Passed) {
        if theirs.checks.iter().any(|c| c.name == check.name && c.status == Status::Passed) {
            out.push(format!("{}: {}", check.name, check.detail));
            named.insert(check.name.as_str());
        }
    }
    let plan = &candidate.plan;
    let passed = |record: &SimRecord| {
        let mut passed = BTreeMap::<String, usize>::new();
        for r in record.rounds.iter().filter(|r| (plan.first..plan.first + plan.rounds).contains(&r.round)) {
            *passed.entry(r.scenario.clone()).or_default() += usize::from(r.outcome == Outcome::Pass);
        }
        passed
    };
    let mine = passed(candidate);
    for (scenario, kept) in passed(initial) {
        let got = mine.get(&scenario).copied().unwrap_or(0);
        // (A scenario whose own check already named the loss is not named twice.)
        if got < kept && !named.contains(scenario.as_str()) {
            out.push(format!("{scenario}: {got} of the record's rounds passed, against {kept} at the starting values"));
        }
    }
    let passes = |record: &SimRecord, id: &RoundId| {
        record.rounds.iter().any(|r| r.scenario == id.scenario && r.round == id.round && r.outcome == Outcome::Pass)
    };
    for id in &plan.extra {
        if passes(initial, id) && !passes(candidate, id) {
            out.push(format!("{} hunted round {} lost", id.scenario, id.round));
        }
    }
    out
}

/// A digest of the simulation's Lua (every `.lua` file under its roots, links followed, but the tuned one, the
/// search's own evidence, `.lab` and `.git`), each file named by its place under its root (as `require` names it,
/// so the same project anywhere gives the same digest), so values found against code that changed are not written.
fn sources(roots: &[PathBuf], tuned: &Path, evidence: Option<&Path>) -> Result<String> {
    let mut files = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<(usize, PathBuf)> = roots.iter().cloned().enumerate().collect();
    while let Some((root, dir)) = stack.pop() {
        let real = dir.canonicalize()?;
        if evidence.is_some_and(|e| real.starts_with(e)) || !seen.insert(real) {
            continue;
        }
        for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
            let path = entry?.path();
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if meta.is_dir() && !matches!(path.file_name().and_then(|n| n.to_str()), Some(".lab" | ".git")) {
                stack.push((root, path));
            } else if meta.is_file() && path.extension().is_some_and(|e| e == "lua") && path.canonicalize()? != tuned {
                let place = path.strip_prefix(&roots[root]).unwrap_or(&path);
                files.insert((root, crate::display_path(place).into_owned()), path);
            }
        }
    }
    let mut hash = Sha256::new();
    for ((root, place), file) in files {
        hash.update(format!("{root}:{place}").as_bytes());
        hash.update([0]);
        hash.update(std::fs::read(&file).with_context(|| format!("read {}", file.display()))?);
        hash.update([0]);
    }
    Ok(crate::package::hex(&hash.finalize()))
}

pub struct Options {
    pub root: PathBuf,
    pub evidence: Option<PathBuf>,
    pub seed: Option<u32>,
    pub write: bool,
    pub game: Option<PathBuf>,
    pub wait: Wait,
    pub workers: Option<usize>,
    pub instructions: Option<u64>,
    pub trial_deadline: Option<Duration>,
}

/// How a search ended, including the machine outcome when a trial could not finish, and what moved and why.
pub struct Finished {
    pub evidence: PathBuf,
    pub status: Status,
    pub interrupted: bool,
    pub decision: String,
    pub summary: Vec<String>,
}

#[derive(Debug)]
struct TrialStop(Status, bool, String);
impl std::fmt::Display for TrialStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.2)
    }
}
impl std::error::Error for TrialStop {}

fn check_interrupt() -> Result<()> {
    if guard::interrupted() {
        return Err(TrialStop(Status::Stopped, true, "interrupted".into()).into());
    }
    Ok(())
}

/// Why a trial gave nothing to judge: the machine stopped it, or a round raised (named), or it did not finish.
fn unjudged(label: &str, run: &sim::Finished) -> anyhow::Error {
    let interrupted = run.interrupted || guard::interrupted();
    if let Some(c) = run.report.checks.iter().find(|c| matches!(c.status, Status::Stopped | Status::NotRun)) {
        return TrialStop(c.status, interrupted, format!("{label}: {}", c.detail)).into();
    }
    let raised =
        SimRecord::read(&run.dir).ok().and_then(|r| r.rounds.into_iter().find(|r| r.outcome == Outcome::Error));
    let why = match raised {
        Some(r) => format!("{} round {} raised: {}", r.scenario, r.round, r.note),
        None => run
            .report
            .checks
            .iter()
            .find(|c| c.status != Status::Passed)
            .map_or_else(|| "incomplete simulation".to_owned(), |c| c.detail.clone()),
    };
    TrialStop(Status::Failed, interrupted, format!("{label}: {why}")).into()
}

fn append(log: &mut File, event: Value) -> Result<()> {
    serde_json::to_writer(&mut *log, &event)?;
    writeln!(log)?;
    Ok(())
}

/// Each evaluation uses the same sim-worker entry point as sim::run. Runs are serial across
/// candidates and parallel only within the guarded worker. Evidence is appended before writeback.
pub fn run(
    o: &Options,
    machine: &Config,
    worker: impl Fn() -> Command,
    mut note: impl FnMut(&str),
) -> Result<Finished> {
    let manifest = o.root.join("stagehand.toml");
    let declarations = std::fs::read_to_string(&manifest).with_context(|| format!("read {}", manifest.display()))?;
    let project: Project = toml::from_str(&declarations).with_context(|| format!("parse {}", manifest.display()))?;
    let spec = project.tune.context("project has no [tune] section")?;
    let sim = project.sim.context("tuning needs [sim]")?;
    ensure!(!spec.parameters.is_empty() && spec.passes > 0, "declare parameters and at least one search pass");
    ensure!(
        spec.train_rounds >= 2 && spec.validation_rounds >= 2,
        "training and validation each need at least two rounds per scenario"
    );
    ensure!(spec.margin.is_finite() && spec.margin >= 0.0, "margin must be finite and nonnegative");
    let constants = constants::Constants::read(&o.root, &spec.file, &spec.parameters)?;
    let target = o.root.join(&spec.file).canonicalize()?;
    // The game's facts, what play measured and the record are never moved to win in the model.
    let facts = project.facts.iter().flat_map(|f| f.module.iter().chain(&f.fingerprints));
    let measured = project.calibrate.iter().map(|c| &c.module);
    for reserved in facts.chain(measured).chain([&sim.baseline]) {
        let other = o.root.join(reserved);
        ensure!(!other.try_exists()? || other.canonicalize()? != target, "tune.file overlaps {}", reserved.display());
    }
    // The simulation finds tune.file through require, from one of its roots: each candidate is played from a copy
    // at the same place in a folder searched first, so the mod's own code reads it as it reads the shipped file. A
    // root searched earlier must hold nothing at that place, or the shipped require would find that instead.
    let roots = crate::lua::project_dirs(&o.root, &sim.roots, "[sim] roots")?;
    let mut places = Vec::new();
    for (i, root) in roots.iter().enumerate() {
        let Ok(place) = target.strip_prefix(root) else { continue };
        for earlier in &roots[..i] {
            let other = earlier.join(place);
            ensure!(
                !other.exists() || other.canonicalize()? == target,
                "require finds {} before tune.file, so the values tune would write could never be read",
                other.display()
            );
        }
        places.push(place.to_path_buf());
    }
    ensure!(!places.is_empty(), "tune.file must lie under one of [sim] roots, where the simulation's require finds it");
    let baseline = Baseline::read(&o.root.join(&sim.baseline))?;
    let mut train_first = sim.rounds.max(spec.validation_rounds);
    if let Some(b) = baseline {
        train_first = train_first.max(b.rounds);
        for h in b.hunted {
            train_first = train_first.max(h.round.checked_add(1).context("hunted round out of range")?);
        }
    }
    // Before the evidence folder exists, so a walk that fails leaves nothing behind.
    let code = sources(&roots, &target, None)?;
    let evidence = crate::lua::evidence_dir(&o.root, o.evidence.as_deref(), "tune")?;
    note(&format!("tune evidence in {}", evidence.display()));
    let kept = evidence.canonicalize()?;
    // Unless given, the seed comes from what is searched: the project's seed, the file, [tune] and the
    // simulation's Lua. A changed range, file or model gets rounds no earlier search has judged on; the same inputs
    // repeat the same search.
    let seed = o.seed.unwrap_or_else(|| {
        let mut hash = Sha256::new();
        hash.update(sim.seed.to_le_bytes());
        hash.update(constants.source().as_bytes());
        hash.update(serde_json::to_string(&spec).unwrap_or_default().as_bytes());
        hash.update(code.as_bytes());
        let digest = hash.finalize();
        u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
    });
    let mut log = File::create_new(evidence.join("tune.jsonl"))?;
    append(
        &mut log,
        json!({"event":"start","seed":seed,"seed_given":o.seed.is_some(),"train_first":train_first,"validation_first":0,"config":spec,"initial":constants.initial,"write":o.write}),
    )?;
    let mut trial = 0usize;
    // `rounds` is a block (first, count) played on the search's seed; `None` plays the project's own record as a
    // plain `stagehand sim` does.
    let mut simulate = |values: &Values, rounds: Option<(u64, u64)>| -> Result<(String, sim::Finished)> {
        check_interrupt()?;
        trial += 1;
        let label = format!("trial-{trial}");
        let overlay = evidence.join("constants").join(&label);
        let text = constants.render(values);
        for place in &places {
            let file = overlay.join(place);
            std::fs::create_dir_all(file.parent().context("tune.file has no folder")?)?;
            std::fs::write(&file, &text).with_context(|| format!("write {}", file.display()))?;
        }
        let options = sim::Options {
            root: o.root.clone(),
            evidence: Some(evidence.join(&label)),
            only: None,
            rounds: rounds.map(|(_, count)| count),
            first: rounds.map(|(first, _)| first),
            hunt: None,
            seed: rounds.map(|_| seed),
            set: Vec::new(),
            overlay: Some(overlay),
            record: false,
            compare: None,
            workers: o.workers,
            game: o.game.clone(),
            instructions: o.instructions,
            wait: o.wait,
            deadline: o.trial_deadline,
        };
        Ok((label, sim::run(&options, machine, worker(), &mut note)?))
    };
    let mut summary = Vec::new();
    let search = (|| -> Result<&str> {
        let mut scenarios = None;
        // A candidate played on a block once is not played on it again (the seeded rounds go the same way).
        let mut played = HashMap::<(String, u64, u64), (String, Scores)>::new();
        let mut evaluate = |values: &Values, first: u64, rounds: u64, log: &mut File| -> Result<Scores> {
            let key = (serde_json::to_string(values)?, first, rounds);
            let (label, scores, cached) = match played.get(&key) {
                Some((label, scores)) => (label.clone(), scores.clone(), true),
                None => {
                    let (label, run) = simulate(values, Some((first, rounds)))?;
                    if !run.scorable {
                        return Err(unjudged(&label, &run));
                    }
                    let record = SimRecord::read(&run.dir)?;
                    let names: BTreeSet<_> = record.scenarios.iter().map(|s| s.name.clone()).collect();
                    ensure!(
                        !names.is_empty() && scenarios.get_or_insert_with(|| names.clone()) == &names,
                        "{label}: scenarios changed during search"
                    );
                    let scores = spec.scores(&record, first, rounds).with_context(|| label.clone())?;
                    played.insert(key, (label.clone(), scores.clone()));
                    (label, scores, false)
                }
            };
            let score = total(&scores)?;
            append(
                log,
                json!({"event":"score","trial":label,"cached":cached,"first":first,"rounds":rounds,"values":values,"score":score}),
            )?;
            Ok(scores)
        };
        let mut values = constants.initial.clone();
        let first = evaluate(&values, train_first, spec.train_rounds, &mut log)?;
        // The held-out rounds must be able to show a gain beyond chance at all: as many wins as they hold.
        let held = spec.validation_rounds as usize * first.keys().map(|(s, _)| s).collect::<BTreeSet<_>>().len();
        ensure!(
            sign_chance(held, 0) < crate::calibrate::LEVEL,
            "{held} held-out rounds could never show a gain beyond chance: raise validation_rounds"
        );
        let mut best = total(&first)?;
        let mut moved = false;
        for pass in 1..=spec.passes {
            let mut winner = None;
            let mut top = best;
            for (key, p) in &spec.parameters {
                for candidate in p.neighbors(values[key]) {
                    let mut proposal = values.clone();
                    proposal.insert(key.clone(), candidate);
                    let score = total(&evaluate(&proposal, train_first, spec.train_rounds, &mut log)?)?;
                    moved |= score != best;
                    if spec.beats(score, top) && spec.better(score, best) {
                        winner = Some((key, candidate));
                        top = score;
                    }
                }
            }
            let Some((key, value)) = winner else { break };
            append(
                &mut log,
                json!({"event":"move","pass":pass,"key":key,"from":values[key],"to":value,"old_score":best,"score":top}),
            )?;
            summary.push(format!("moved {key} from {} to {value}: training {best} to {top}", values[key]));
            values.insert(key.clone(), value);
            best = top;
        }
        if values == constants.initial {
            return Ok(if moved {
                "no training gain"
            } else {
                "no training gain: no candidate changed the score (does the simulation read tune.file through require?)"
            });
        }
        // The held-out rounds must show the gain too: by the margin in total, and round for round beyond chance.
        let original = evaluate(&constants.initial, 0, spec.validation_rounds, &mut log)?;
        let found = evaluate(&values, 0, spec.validation_rounds, &mut log)?;
        let (mut wins, mut lost) = (0, 0);
        for (round, &theirs) in &original {
            let mine =
                *found.get(round).with_context(|| format!("{} round {} was not played twice", round.0, round.1))?;
            wins += usize::from(spec.beats(mine, theirs));
            lost += usize::from(spec.beats(theirs, mine));
        }
        let (before, after) = (total(&original)?, total(&found)?);
        let chance = sign_chance(wins, lost);
        let accepted = spec.better(after, before) && chance < crate::calibrate::LEVEL;
        append(
            &mut log,
            json!({"event":"validation","initial_score":before,"candidate_score":after,"wins":wins,"losses":lost,"chance":chance,"accepted":accepted,"values":values}),
        )?;
        summary.push(format!(
            "held-out rounds: {before} to {after}, better in {wins} and worse in {lost} of the rounds that differ (by chance {chance:.3e})"
        ));
        if !accepted {
            return Ok("rejected on held-out rounds");
        }
        // Nor may it cost what the project's record holds: both values in plain runs of the record, scenario by
        // scenario and hunted round by hunted round, and no round of the candidate's may raise.
        let mut record = |values: &Values| -> Result<(String, (SimRecord, Report))> {
            let (label, run) = simulate(values, None)?;
            if let Some(c) = run.report.checks.iter().find(|c| matches!(c.status, Status::Stopped | Status::NotRun)) {
                return Err(TrialStop(
                    c.status,
                    run.interrupted || guard::interrupted(),
                    format!("{label}: {}", c.detail),
                )
                .into());
            }
            let record = SimRecord::read(&run.dir).with_context(|| format!("{label}: the record's run"))?;
            Ok((label, (record, run.report)))
        };
        let (mine, candidate) = record(&values)?;
        let (theirs, initial) = record(&constants.initial)?;
        let named = |r: &SimRecord| r.scenarios.iter().map(|s| s.name.clone()).collect::<BTreeSet<_>>();
        ensure!(named(&candidate.0) == named(&initial.0), "scenarios changed during search");
        let lost = losses(&candidate, &initial);
        append(&mut log, json!({"event":"record","trials":[mine, theirs],"losses":lost,"taken":lost.is_empty()}))?;
        if !lost.is_empty() {
            summary.push(format!("the project's record: {}", lost.join("; ")));
            return Ok("validated, but it loses what the project's record holds: not taken");
        }
        summary.push("the project's record: nothing lost".into());
        if !o.write {
            return Ok("validated (preview)");
        }
        check_interrupt()?;
        // Serialize compare-and-replace on a stable file. Locking the Lua file itself would lock
        // the old inode after rename and prevent other processes reading it on Windows.
        let lab = o.root.join(".lab");
        std::fs::create_dir_all(&lab)?;
        let lock = File::options().read(true).write(true).create(true).truncate(false).open(lab.join("tune.lock"))?;
        lock.try_lock().context("another tune is writing this project")?;
        ensure!(std::fs::read_to_string(&manifest)? == declarations, "stagehand.toml changed during search");
        ensure!(sources(&roots, &target, Some(&kept))? == code, "the simulation's Lua changed during search");
        constants.write(&values)?;
        Ok("validated and written")
    })();
    let (status, interrupted, decision) = match search {
        Ok(message) => (Status::Passed, false, message.to_owned()),
        Err(e) => {
            let (status, interrupted) = e.downcast_ref::<TrialStop>().map_or((Status::Failed, false), |s| (s.0, s.1));
            (status, interrupted, format!("{e:#}"))
        }
    };
    append(&mut log, json!({"event":"finish","status":status,"decision":decision}))?;
    Ok(Finished { evidence, status, interrupted, decision, summary })
}

#[cfg(test)]
mod tests {
    use super::sign_chance;

    #[test]
    fn the_sign_chance_is_the_binomial_tail_by_hand() {
        // Eight wins of eight: 1 / 2^8. Six of eight: (C(8, 6) + C(8, 7) + C(8, 8)) / 2^8 = 37 / 256.
        assert!((sign_chance(8, 0) - 1.0 / 256.0).abs() < 1e-15);
        assert!((sign_chance(6, 2) - 37.0 / 256.0).abs() < 1e-15);
        assert_eq!(sign_chance(0, 5), 1.0);
        assert!((sign_chance(1, 0) - 0.5).abs() < 1e-15);
    }
}
