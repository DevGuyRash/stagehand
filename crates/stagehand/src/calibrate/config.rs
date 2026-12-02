//! Project configuration for measurements already emitted as session event fields.
use super::{
    Comparison, LEVEL, Reading, Run, SamplingUnit, Statistic, Value, judge, tally, write_aside_report, write_module,
};
use crate::{display_path, package::Project};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calibration {
    pub module: PathBuf,
    pub aside: Option<PathBuf>,
    /// Session evidence folders, inside the project: the module names them, so it names no machine's paths.
    pub runs: Vec<PathBuf>,
    pub measure: BTreeMap<String, Measurement>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    pub event: String,
    pub source: Option<String>,
    pub field: String,
    /// Inclusive validity limits in the field's own units. A reading beyond them is kept out of the measured values
    /// and counted, by reason; conformance still judges it.
    pub min: Option<f64>,
    pub max: Option<f64>,
    #[serde(default)]
    pub compare: Statistic,
    pub sampling: Option<SamplingUnit>,
}

impl Calibration {
    pub fn read(root: &Path) -> Result<Self> {
        Project::read(root)?.calibrate.context("no [calibrate] in stagehand.toml")
    }

    fn load(&self, root: &Path, dir: &Path) -> Result<Run> {
        let path = root.join(dir).join("events.jsonl");
        let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        Run::measure(display_path(dir).into_owned(), &bytes, |bytes| {
            let text = std::str::from_utf8(bytes)?;
            let mut readings = Vec::new();
            for (i, line) in text.lines().enumerate() {
                let at = format!("events.jsonl:{}", i + 1);
                let event: serde_json::Value = serde_json::from_str(line).with_context(|| format!("parse {at}"))?;
                let kind = event["kind"].as_str().with_context(|| format!("{at}: missing event kind"))?;
                let source = event["source"].as_str().with_context(|| format!("{at}: missing event source"))?;
                for (name, m) in &self.measure {
                    if m.event != kind || m.source.as_deref().is_some_and(|s| s != source) {
                        continue;
                    }
                    let value = match event.get(&m.field).map(crate::session::events::number) {
                        None => Value::Unreadable(format!("no {}", m.field)),
                        Some(None) => Value::Unreadable(format!("{} is neither a number nor a boolean", m.field)),
                        Some(Some(x)) => match (m.min, m.max) {
                            (Some(lo), _) if x < lo => Value::SetAside(x, format!("{} under {lo}", m.field)),
                            (_, Some(hi)) if x > hi => Value::SetAside(x, format!("{} over {hi}", m.field)),
                            _ => Value::Used(x),
                        },
                    };
                    readings.push(Reading { kind: name.clone(), location: at.clone(), value });
                }
            }
            Ok(readings)
        })
        .with_context(|| format!("measure {}", path.display()))
    }

    /// The tests one held-out run makes: one a measurement, and one more for each with limits.
    fn tests(&self) -> usize {
        self.measure.values().map(|m| 1 + usize::from(m.min.is_some() || m.max.is_some())).sum()
    }

    fn kinds(&self) -> BTreeMap<String, Statistic> {
        self.measure.iter().map(|(name, m)| (name.clone(), m.compare)).collect()
    }

    fn judged_kinds(&self) -> Result<BTreeMap<String, (Statistic, SamplingUnit)>> {
        self.measure.iter().map(|(name, m)| {
            let sampling = m.sampling.with_context(|| format!(
                "[calibrate.measure.{name}] needs sampling = \"run\" (whole exchangeable sessions, needing hundreds to decide) or sampling = \"reading\" (independent readings within and across sessions)"
            ))?;
            Ok((name.clone(), (m.compare, sampling)))
        }).collect()
    }

    fn runs(&self, root: &Path) -> Result<Vec<Run>> {
        ensure!(!self.runs.is_empty() && !self.measure.is_empty(), "calibration needs runs and measurement kinds");
        for dir in &self.runs {
            ensure!(
                dir.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
                "calibrate run {}: name a folder inside the project, from its root, so the module names no machine's paths",
                dir.display()
            );
        }
        for (name, m) in &self.measure {
            ensure!(
                !name.is_empty() && !m.event.is_empty() && !m.field.is_empty(),
                "empty measurement name, event or field"
            );
            let lo = m.min.unwrap_or(f64::MIN);
            let hi = m.max.unwrap_or(f64::MAX);
            ensure!(lo.is_finite() && hi.is_finite() && lo <= hi, "{name}: invalid measurement limits");
        }
        self.runs.iter().map(|dir| self.load(root, dir)).collect()
    }

    /// Verify or atomically replace the project's generated Lua module, and say what each measurement rests on.
    /// Never regenerate from an incomplete input set.
    pub fn generate(&self, root: &Path, check: bool) -> Result<Vec<String>> {
        self.judged_kinds()?;
        let runs = self.runs(root)?;
        let kinds = self.kinds();
        let module = root.join(&self.module);
        if check {
            write_module(&module, &runs, &kinds, true)?;
            if self.aside.is_some() {
                let aside = self.checked_aside(root, &Project::read(root)?)?;
                super::write_asides(&aside, &runs, &kinds, true)?;
            }
        } else {
            let aside = self.checked_aside(root, &Project::read(root)?)?;
            ensure!(module.extension().is_some_and(|e| e == "lua"), "calibration module needs a .lua path");
            write_aside_report(&aside, &runs, &kinds)?;
            write_module(&module, &runs, &kinds, false)
                .with_context(|| format!("all excluded readings in {}", crate::display_path(&aside)))?;
        }
        Ok(tally(&runs, &kinds))
    }

    /// The calibration module's companion report with one JSON object per excluded reading.
    pub fn aside_report(&self) -> PathBuf {
        self.aside.clone().unwrap_or_else(|| PathBuf::from(".lab/calibrate/aside.jsonl"))
    }

    pub(crate) fn checked_aside(&self, root: &Path, project: &Project) -> Result<PathBuf> {
        let configured = self.aside_report();
        ensure!(configured.extension().is_some_and(|ext| ext == "jsonl"), "[calibrate] aside must name a .jsonl file");
        let aside = resolved_path(&root.join(&configured))?;
        let source = resolved_path(&root.join(&project.mod_.source))?;
        ensure!(!aside.starts_with(source), "[calibrate] aside must be outside [mod] source");
        for extra in &project.package.extra {
            ensure!(
                aside != resolved_path(&root.join(extra))?,
                "[calibrate] aside must not be included in [package] extra"
            );
        }
        for run in &self.runs {
            ensure!(
                aside != resolved_path(&root.join(run).join("events.jsonl"))?,
                "[calibrate] aside overlaps a calibration input"
            );
        }
        Ok(aside)
    }

    /// With an explicit holdout, all configured runs train the judgment. Otherwise each configured run is held out
    /// once. The module must be what the runs give, so what is judged is what ships. The tests that can say outside
    /// share [`LEVEL`]: each row's test of its readings, and its test of what it set aside where the measurement has
    /// limits that can set a reading aside.
    pub fn conform(&self, root: &Path, holdout: Option<&Path>) -> Result<Vec<Comparison>> {
        let kinds = self.judged_kinds()?;
        let runs = self.runs(root)?;
        write_module(&root.join(&self.module), &runs, &self.kinds(), true)
            .context("the module is not what the runs give: run stagehand calibrate first")?;
        let runs: Vec<_> = runs.iter().collect();
        if let Some(dir) = holdout {
            let held = self.load(root, dir)?;
            return judge(&runs, &held, &kinds, LEVEL / self.tests() as f64);
        }
        let level = LEVEL / (runs.len() * self.tests()) as f64;
        Ok(super::conform::judge_folds(&runs, 0..runs.len(), &kinds, level)?.into_iter().flatten().collect())
    }
}

// Resolve links in existing ancestors as well as the file itself, even on the first generation.
fn resolved_path(path: &Path) -> Result<PathBuf> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if path.is_symlink() {
                return Err(e).with_context(|| format!("resolve {}", path.display()));
            }
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            Ok(resolved_path(parent)?.join(path.file_name().context("output path needs a name")?))
        }
        Err(e) => Err(e).with_context(|| format!("resolve {}", path.display())),
    }
}
