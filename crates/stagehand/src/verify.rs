//! Running a check and judging it, and the report every check ends in.
//!
//! As in LuaBuddy's verifier, a check passes only when it ends by itself with status 0, its pass marker is in its
//! output and none of its fail markers is: an exit status of 0 alone never passes.

use crate::machine::{Limits, Outcome, guard};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    #[serde(rename = "PASSED")]
    Passed,
    #[serde(rename = "FAILED")]
    Failed,
    /// It never started (the machine had no room for it, or a step before it failed).
    #[serde(rename = "NOT RUN")]
    NotRun,
    /// The machine's guard stopped it: not the mod's failure.
    #[serde(rename = "STOPPED")]
    Stopped,
}

impl Status {
    pub fn word(self) -> &'static str {
        match self {
            Status::Passed => "PASSED",
            Status::Failed => "FAILED",
            Status::NotRun => "NOT RUN",
            Status::Stopped => "STOPPED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub status: Status,
    pub detail: String,
    pub seconds: f64,
    pub log: Option<PathBuf>,
}

/// What a captured run did.
#[derive(Debug)]
pub struct Captured {
    pub outcome: Outcome,
    /// Its standard output and error, as written to its log.
    pub output: String,
    pub seconds: f64,
    pub log: PathBuf,
}

/// Run `command` under the guard, its output and errors written to `log`, stopped at `deadline` if it is still going.
pub fn capture(command: &Command, limits: &Limits, deadline: Option<Duration>, log: &Path) -> Result<Captured> {
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(log).with_context(|| format!("create {}", log.display()))?;
    let (mut prepared, enforcement) = guard::prepare(command, limits);
    prepared.stdin(Stdio::null()).stdout(file.try_clone()?).stderr(file);
    let started = Instant::now();
    let outcome = guard::Guarded::spawn(prepared, enforcement, limits)?.watch(deadline)?;
    let seconds = started.elapsed().as_secs_f64();
    let output = String::from_utf8_lossy(&std::fs::read(log)?).into_owned();
    Ok(Captured { outcome, output, seconds, log: log.to_path_buf() })
}

/// The verdict on a captured run: `pass` must be in its output, no line of it may hold any of `fail`, and it must
/// have ended by itself with status 0. A run the guard stopped is STOPPED, whatever it printed.
pub fn judge(name: &str, captured: &Captured, pass: &str, fail: &[&str]) -> Check {
    let (status, detail) = match &captured.outcome {
        Outcome::Stopped { stop, .. } => (Status::Stopped, stop.to_string()),
        Outcome::Exited(status) => {
            let failed = captured.output.lines().find(|line| fail.iter().any(|f| line.contains(f)));
            if let Some(line) = failed {
                (Status::Failed, format!("fail marker: {}", line.trim()))
            } else if !status.success() {
                (Status::Failed, format!("exit status {}", guard::exit_code(status)))
            } else if !captured.output.contains(pass) {
                (Status::Failed, format!("no `{pass}` in its output"))
            } else {
                (Status::Passed, String::new())
            }
        }
    };
    Check { name: name.to_string(), status, detail, seconds: captured.seconds, log: Some(captured.log.clone()) }
}

/// Every check of a run, written as `report.json` and `report.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub tool: String,
    pub version: String,
    pub started_unix: u64,
    pub os: String,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn new() -> Report {
        Report {
            tool: "stagehand".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            started_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            os: std::env::consts::OS.into(),
            checks: Vec::new(),
        }
    }

    /// Whether every check passed (a report with none has not).
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.status == Status::Passed)
    }

    pub fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    pub fn markdown(&self) -> String {
        let mut text = format!(
            "# Report\n\n{} passed, {} failed, {} not run, {} stopped by the machine's guard.\n\n| Check | Result | Seconds | Detail |\n|---|---|---|---|\n",
            self.count(Status::Passed),
            self.count(Status::Failed),
            self.count(Status::NotRun),
            self.count(Status::Stopped)
        );
        for c in &self.checks {
            text.push_str(&format!(
                "| {} | {} | {:.1} | {} |\n",
                c.name,
                c.status.word(),
                c.seconds,
                c.detail.replace('|', "\\|")
            ));
        }
        text
    }

    /// Write `report.json` and `report.md` into `dir`, each replaced whole (never left half written).
    pub fn write(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        write_whole(&dir.join("report.json"), &(serde_json::to_string_pretty(self)? + "\n"))?;
        write_whole(&dir.join("report.md"), &self.markdown())
    }
}

impl Default for Report {
    fn default() -> Self {
        Self::new()
    }
}

fn write_whole(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}
