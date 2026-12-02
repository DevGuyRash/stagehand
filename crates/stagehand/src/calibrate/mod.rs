//! Measure from recorded runs what only play shows, and judge runs a model was not made from.
//! A Rust lab can extract its own readings from trace bytes with [`Run::measure`], ship [`module`] (or
//! [`write_module`], with its check) and judge its own model's predictions with [`compare`]. The CLI reads session
//! event fields and judges each run against the readings of the others ([`judge`]).

mod config;
mod conform;
pub use config::{Calibration, Measurement};
pub use conform::{Comparison, LEVEL, Range, SamplingUnit, Statistic, Verdict, compare, judge};

use crate::lua::{lua_number, lua_string};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// How many of a measurement's set-aside readings the module lists by name (it counts every one, by reason).
const EXAMPLES: usize = 10;
const REASONS: usize = 10;

/// What one reading gave.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// A number that counts in the measured values.
    Used(f64),
    /// A number kept out of the measured values, and why (outside the measurement's validity limits, say). A
    /// judgment against other runs ([`judge`]) still weighs how many a run sets aside: a game that changed may put
    /// every reading there.
    SetAside(f64, String),
    /// No number at all (the field missing, or not a number), and why.
    Unreadable(String),
}

impl Value {
    fn number(&self) -> Option<f64> {
        match self {
            Value::Used(v) | Value::SetAside(v, _) => Some(*v),
            Value::Unreadable(_) => None,
        }
    }

    fn why(&self) -> Option<&str> {
        match self {
            Value::Used(_) => None,
            Value::SetAside(_, why) | Value::Unreadable(why) => Some(why),
        }
    }
}

/// One observation and where the extractor found it (an event line, a pair of lines).
#[derive(Clone, Debug)]
pub struct Reading {
    pub kind: String,
    pub location: String,
    pub value: Value,
}

/// Measurements from one run, bound to the exact source bytes the extractor saw.
pub struct Run {
    name: String,
    digest: String,
    readings: Vec<Reading>,
}

impl Run {
    pub fn measure(name: String, trace: &[u8], extract: impl FnOnce(&[u8]) -> Result<Vec<Reading>>) -> Result<Self> {
        let readings = extract(trace)?;
        ensure!(!name.is_empty(), "empty run name");
        for r in &readings {
            ensure!(!r.kind.is_empty() && !r.location.is_empty(), "{name}: reading needs a kind and location");
            ensure!(r.value.number().is_none_or(f64::is_finite), "{name} {}: non-finite reading", r.location);
            ensure!(r.value.why().is_none_or(|why| !why.is_empty()), "{name} {}: set aside with no reason", r.location);
        }
        Ok(Self { name, digest: crate::package::hex(&Sha256::digest(trace)), readings })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn readings(&self) -> &[Reading] {
        &self.readings
    }
}

fn independent<'a>(runs: impl IntoIterator<Item = &'a Run>) -> Result<()> {
    let mut names = BTreeSet::new();
    let mut hashes = BTreeSet::new();
    for run in runs {
        ensure!(names.insert(&run.name) && hashes.insert(&run.digest), "duplicate run or trace: {}", run.name);
    }
    Ok(())
}

/// A declared measurement's readings over the runs: the values that count, the runs they came from, and every
/// reading set aside, in run order.
#[derive(Default)]
struct Samples<'a> {
    values: Vec<f64>,
    runs: usize,
    aside: Vec<(&'a str, &'a Reading)>,
}

impl Samples<'_> {
    fn reasons(&self) -> BTreeMap<&str, usize> {
        let mut out = BTreeMap::new();
        for (_, r) in &self.aside {
            *out.entry(r.value.why().unwrap_or_default()).or_default() += 1;
        }
        out
    }
}

fn samples<'a>(runs: &[&'a Run], declared: &'a BTreeMap<String, Statistic>) -> BTreeMap<&'a str, Samples<'a>> {
    let mut kinds: BTreeMap<_, _> = declared.keys().map(|k| (k.as_str(), Samples::default())).collect();
    for run in runs {
        let mut used = BTreeSet::new();
        for reading in &run.readings {
            let Some(s) = kinds.get_mut(reading.kind.as_str()) else { continue };
            match reading.value {
                Value::Used(v) => {
                    s.values.push(v);
                    if used.insert(reading.kind.as_str()) {
                        s.runs += 1;
                    }
                }
                _ => s.aside.push((&run.name, reading)),
            }
        }
    }
    kinds
}

fn sorted(runs: &[Run]) -> Vec<&Run> {
    let mut runs: Vec<_> = runs.iter().collect();
    runs.sort_by_key(|r| &r.name);
    runs
}

/// Generate a deterministic Lua module: each run's digest, then for every declared measurement how many readings
/// count and from how many runs, their least, median, greatest and mean, the exclusion count, and bounded
/// summaries of the reasons and examples. Readings of kinds not declared stay with the mod's own predictor. A measurement with
/// no reading that counts gets its counts and no estimate; when none has one, nothing is generated.
pub fn module(runs: &[Run], declared: &BTreeMap<String, Statistic>) -> Result<String> {
    independent(runs)?;
    let runs = sorted(runs);
    let kinds = samples(&runs, declared);
    if kinds.values().all(|s| s.values.is_empty()) {
        let mut why = String::from("no usable readings across calibration runs");
        for line in tally_of(&kinds) {
            write!(why, "\n{line}")?;
        }
        bail!("{why}");
    }
    let mut out = String::from("-- Generated by stagehand calibrate.\nreturn {\n  runs = {\n");
    for r in &runs {
        writeln!(out, "    [{}] = \"{}\",", lua_string(&r.name), r.digest)?;
    }
    out.push_str("  },\n  measurements = {\n");
    for (kind, mut s) in kinds {
        write!(out, "    [{}] = {{ n = {}, runs = {},", lua_string(kind), s.values.len(), s.runs)?;
        if !s.values.is_empty() {
            let v = &mut s.values;
            v.sort_by(f64::total_cmp);
            let mid = v.len() / 2;
            let median = if v.len() % 2 == 1 { v[mid] } else { v[mid - 1].midpoint(v[mid]) };
            write!(
                out,
                " min = {}, median = {}, max = {}, mean = {},",
                lua_number(v[0]),
                lua_number(median),
                lua_number(v[v.len() - 1]),
                lua_number(mean(v))
            )?;
        }
        write!(out, " aside = {}, reasons = {{", s.aside.len())?;
        let mut other_reasons = 0;
        for (i, (why, count)) in s.reasons().into_iter().enumerate() {
            if i < REASONS {
                write!(out, " [{}] = {count},", lua_string(why))?;
            } else {
                other_reasons += count;
            }
        }
        out.push_str(" },");
        if other_reasons != 0 {
            write!(out, " other_reasons = {other_reasons},")?;
        }
        out.push_str(" examples = {");
        for (run, reading) in s.aside.iter().take(EXAMPLES) {
            write!(out, "\n      {{ run = {}, at = {},", lua_string(run), lua_string(&reading.location))?;
            if let Some(v) = reading.value.number() {
                write!(out, " value = {},", lua_number(v))?;
            }
            write!(out, " reason = {} }},", lua_string(reading.value.why().unwrap_or_default()))?;
        }
        out.push_str(" } },\n");
    }
    out.push_str("  },\n}\n");
    Ok(out)
}

/// One line per declared measurement: what it rests on and what was set aside, and a warning for one that gets no
/// estimate (the mod's Lua would find its values missing).
pub fn tally(runs: &[Run], declared: &BTreeMap<String, Statistic>) -> Vec<String> {
    tally_of(&samples(&sorted(runs), declared))
}

fn tally_of(kinds: &BTreeMap<&str, Samples<'_>>) -> Vec<String> {
    kinds
        .iter()
        .map(|(kind, s)| {
            let reasons = s.reasons().iter().map(|(why, n)| format!("{why}: {n}")).collect::<Vec<_>>().join(", ");
            let aside = if s.aside.is_empty() { String::new() } else { format!(" ({reasons})") };
            if s.values.is_empty() {
                format!(
                    "{kind}: no usable reading, {} set aside{aside}; the module gives it no estimate",
                    s.aside.len()
                )
            } else {
                format!("{kind}: {} readings from {} runs, {} set aside{aside}", s.values.len(), s.runs, s.aside.len())
            }
        })
        .collect()
}

pub(crate) fn mean(v: &[f64]) -> f64 {
    // Compensated summation retains small readings between large, opposite readings.
    fn sum(v: &[f64], scale: f64) -> f64 {
        let (mut total, mut correction) = (0.0_f64, 0.0);
        for value in v {
            let x = value / scale;
            let next = total + x;
            correction += if total.abs() >= x.abs() { (total - next) + x } else { (x - next) + total };
            total = next;
        }
        total + correction
    }
    if v.iter().all(|x| x.to_bits() == v[0].to_bits()) {
        return v[0];
    }
    let total = sum(v, 1.0);
    if total.is_finite() {
        return total / v.len() as f64;
    }
    let scale = v.iter().map(|x| x.abs()).fold(0.0, f64::max);
    (sum(v, scale) / v.len() as f64).clamp(-1.0, 1.0) * scale
}

/// Generate or verify a mod's Lua module, including modules built with custom Rust extractors.
/// Check mode only reads. Generation creates missing parent directories and replaces the module whole.
/// Use [`write_aside_report`] to list all exclusions at an evidence path outside the shipped files.
pub fn write_module(path: &Path, runs: &[Run], kinds: &BTreeMap<String, Statistic>, check: bool) -> Result<()> {
    ensure!(path.extension().is_some_and(|e| e == "lua"), "calibration module needs a .lua path");
    let text = module(runs, kinds)?;
    if check {
        let current = std::fs::read(path).with_context(|| format!("check {}", crate::display_path(path)))?;
        ensure!(
            current == text.as_bytes(),
            "{} differs from source runs: run stagehand calibrate",
            crate::display_path(path)
        );
    } else {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        crate::lua::write_whole(path, &text)?;
    }
    Ok(())
}

/// Write a complete companion list for a module produced from the same runs and measurement kinds.
pub fn write_aside_report(path: &Path, runs: &[Run], kinds: &BTreeMap<String, Statistic>) -> Result<()> {
    independent(runs)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    write_asides(path, runs, kinds, false)
}

fn write_asides(path: &Path, runs: &[Run], kinds: &BTreeMap<String, Statistic>, check: bool) -> Result<()> {
    let mut out = String::new();
    for run in sorted(runs) {
        for reading in run.readings().iter().filter(|r| kinds.contains_key(&r.kind)) {
            let Some(reason) = reading.value.why() else { continue };
            let entry = serde_json::json!({
                "run": run.name(), "kind": reading.kind, "at": reading.location,
                "value": reading.value.number(), "reason": reason,
            });
            writeln!(out, "{entry}")?;
        }
    }
    if check {
        let current = std::fs::read(path).with_context(|| format!("check {}", crate::display_path(path)))?;
        ensure!(
            current == out.as_bytes(),
            "{} differs from source runs: run stagehand calibrate",
            crate::display_path(path)
        );
        Ok(())
    } else {
        crate::lua::write_whole(path, &out)
    }
}
