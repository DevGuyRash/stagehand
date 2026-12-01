//! Unit runs: a mod's own test files run in kahlua-rs, each in a fresh state of its own, as the game's Kahlua or
//! upstream Kahlua2 runs them.
//!
//! A mod's `stagehand.toml` names, under `[unit]`, the test files (globs) and the module roots `require` searches. Each
//! file gets `ARGS`, `clock()` and Lua 5.1's `package` table with a `require` that honours `package.loaded` and
//! `package.preload`, so a test can stub a module before requiring the code that uses it. A file passes when it runs
//! to its end without raising, and, where the project asks, when its output holds the pass pattern and none of the
//! fail patterns. Unit runs are light: they keep to the lab's cores and priority under the guard, but take no heavy
//! slot and wait for no memory.

pub mod doubles;
pub mod worker;

use crate::display_path;
use crate::lua::{self, Environment, unescape};
use crate::machine::{self, Config, Limits};
use crate::package::{Project, matches};
use crate::verify::{Check, Report, Status};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, BufWriter, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// `[unit]` in a mod's `stagehand.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitSection {
    /// The test files, as globs from the project's root (`*` any name's characters, `**` any folders).
    pub tests: Vec<String>,
    /// Where `require` looks, in order, from the project's root; each test file's own folder is searched last.
    #[serde(default)]
    pub roots: Vec<PathBuf>,
    #[serde(default)]
    pub environment: Environment,
    /// Every file's `ARGS`.
    #[serde(default)]
    pub args: Vec<String>,
    /// How long one file may run, in seconds.
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
    /// A line every passing file prints (a regular expression).
    #[serde(default)]
    pub pass: Option<String>,
    /// Lines no passing file prints (regular expressions).
    #[serde(default)]
    pub fail: Vec<String>,
    /// Give files `require "stagehand/doubles"`: game doubles generated from the API in the game's jar.
    #[serde(default)]
    pub doubles: bool,
}

fn default_timeout() -> u64 {
    180
}

/// What a run asked for, from the command line.
#[derive(Debug, Clone)]
pub struct Options {
    /// The project's root (the folder with stagehand.toml).
    pub root: PathBuf,
    /// The run's evidence folder (default: `.lab/unit-<time>` in the root).
    pub evidence: Option<PathBuf>,
    /// These files instead of the section's globs.
    pub files: Vec<PathBuf>,
    /// Only the files whose path holds this.
    pub only: Option<String>,
    pub workers: Option<usize>,
    /// The game's folder, for the `pz` environment.
    pub game: Option<PathBuf>,
    /// How long one file may run, in seconds (default: the section's).
    pub timeout_s: Option<u64>,
    /// Each file's limit on VM instructions.
    pub instructions: Option<u64>,
    /// `ARGS` after the section's own.
    pub args: Vec<String>,
    pub deadline: Option<Duration>,
}

/// The test files the section's globs name under `root`, in path order. Each glob is looked for from its own fixed
/// folders (`tests/unit` for `tests/unit/test_*.lua`), never through a linked folder, `.git`, `.lab` or `target`, and a
/// folder that cannot be read is passed over.
pub fn test_files(root: &Path, globs: &[String]) -> Result<Vec<PathBuf>> {
    fn walk(root: &Path, dir: &Path, glob: &str, out: &mut std::collections::BTreeSet<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            // The entry's own type, not what a link points at: a folder linked back into the tree is never walked twice.
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !matches!(entry.file_name().to_str(), Some(".git" | ".lab" | "target")) {
                    walk(root, &path, glob, out);
                }
            } else if !kind.is_symlink()
                && let Ok(relative) = path.strip_prefix(root)
            {
                let relative = relative.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>();
                if matches(glob, &relative.join("/")) {
                    out.insert(path);
                }
            }
        }
    }
    let mut found = std::collections::BTreeSet::new();
    for glob in globs {
        let fixed: Vec<&str> = glob.split('/').take_while(|part| !part.contains('*')).collect();
        // A glob with no wildcard names one file; its fixed part is then every folder above that file.
        let fixed = if fixed.len() == glob.split('/').count() { &fixed[..fixed.len() - 1] } else { &fixed[..] };
        let start = fixed.iter().fold(root.to_path_buf(), |dir, part| dir.join(part));
        walk(root, &start, glob, &mut found);
    }
    Ok(found.into_iter().collect())
}

/// How one file ended, as the child reported it.
#[derive(Debug, Clone, PartialEq)]
pub struct FileEnd {
    pub status: String,
    pub ms: u64,
    pub instructions: u64,
    pub error: String,
}

/// What one file printed, kept as it comes rather than whole: how many lines, whether one matched the pass pattern,
/// the first that matched a fail pattern, and the last that was not blank.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Printed {
    pub lines: usize,
    pub pass_seen: bool,
    pub fail_line: Option<String>,
    pub last: Option<String>,
}

impl Printed {
    fn add(&mut self, line: &str, patterns: &Patterns) {
        self.lines += 1;
        if patterns.pass.as_ref().is_some_and(|p| p.is_match(line)) {
            self.pass_seen = true;
        }
        if self.fail_line.is_none() && patterns.fail.iter().any(|p| p.is_match(line)) {
            self.fail_line = Some(shortened(line.trim(), 160));
        }
        if !line.trim().is_empty() {
            self.last = Some(shortened(line.trim(), 160));
        }
    }
}

/// What a line of the child's output was.
#[derive(Debug, PartialEq)]
pub enum Event<'a> {
    /// A file printed this.
    Line(usize, &'a str),
    /// A file ended.
    End(usize),
    /// The child said what environment it built.
    Environment,
    Other,
}

/// Everything the child reported.
#[derive(Debug)]
pub struct Collected {
    patterns: Patterns,
    pub environment: Option<String>,
    pub printed: BTreeMap<usize, Printed>,
    pub ends: BTreeMap<usize, FileEnd>,
    /// Lines in the lab's own voice that could not be read.
    pub malformed: Vec<String>,
    /// Files whose own log could not be written, and why.
    pub log_errors: BTreeMap<usize, String>,
    /// Why `unit.log` could not be written, if it could not.
    pub log_error: Option<String>,
}

impl Collected {
    pub fn new(patterns: Patterns) -> Collected {
        Collected {
            patterns,
            environment: None,
            printed: BTreeMap::new(),
            ends: BTreeMap::new(),
            malformed: Vec::new(),
            log_errors: BTreeMap::new(),
            log_error: None,
        }
    }

    /// Take one line of the child's output: `<file index>\t<line>` for what a file printed, `lab\t...` for the
    /// child's own word. Anything else is not a protocol line, whatever it says.
    pub fn take<'a>(&mut self, line: &'a str) -> Event<'a> {
        let Some((source, rest)) = line.split_once('\t') else { return Event::Other };
        if let Ok(index) = source.parse::<usize>() {
            self.printed.entry(index).or_default().add(rest, &self.patterns);
            return Event::Line(index, rest);
        }
        if source != "lab" {
            return Event::Other;
        }
        let fields: Vec<&str> = rest.split('\t').collect();
        match fields.as_slice() {
            ["STAGEHAND-ENVIRONMENT", text] => {
                self.environment = Some(unescape(text));
                Event::Environment
            }
            ["STAGEHAND-FILE", index, status, ms, instructions, error] => {
                match (index.parse(), ms.parse(), instructions.parse()) {
                    (Ok(index), Ok(ms), Ok(instructions)) => {
                        let error = unescape(error);
                        self.ends.insert(index, FileEnd { status: (*status).to_string(), ms, instructions, error });
                        Event::End(index)
                    }
                    _ => {
                        self.malformed.push(line.to_string());
                        Event::Other
                    }
                }
            }
            _ => {
                self.malformed.push(line.to_string());
                Event::Other
            }
        }
    }
}

/// The patterns a file's output is judged by.
#[derive(Debug, Clone)]
pub struct Patterns {
    pub pass: Option<Regex>,
    pub fail: Vec<Regex>,
}

impl Patterns {
    pub fn new(section: &UnitSection) -> Result<Patterns> {
        let compile = |p: &String| Regex::new(p).with_context(|| format!("[unit] pattern `{p}`"));
        Ok(Patterns {
            pass: section.pass.as_ref().map(compile).transpose()?,
            fail: section.fail.iter().map(compile).collect::<Result<_>>()?,
        })
    }
}

fn first_line(text: &str) -> &str {
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim()
}

fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        text.to_string()
    } else {
        format!("{}...", text.chars().take(most).collect::<String>())
    }
}

/// The verdict on one file: it must have ended by itself, its output must hold the pass pattern (where there is one)
/// and no fail pattern.
pub fn judge_file(end: Option<&FileEnd>, printed: &Printed, patterns: &Patterns, timeout_s: u64) -> (Status, String) {
    let Some(end) = end else {
        return (Status::Failed, "it never finished: the run ended first".to_string());
    };
    match end.status.as_str() {
        "ok" => {}
        "timeout" => return (Status::Failed, format!("still running after {timeout_s} s")),
        "panic" => return (Status::Failed, format!("the interpreter panicked: {}", first_line(&end.error))),
        _ => return (Status::Failed, format!("raised: {}", first_line(&end.error))),
    }
    if let Some(line) = &printed.fail_line {
        return (Status::Failed, format!("fail pattern: {line}"));
    }
    if let Some(pass) = &patterns.pass
        && !printed.pass_seen
    {
        return (Status::Failed, format!("no line matched the pass pattern `{}`", pass.as_str()));
    }
    (Status::Passed, printed.last.clone().unwrap_or_default())
}

/// How a run ended: its folder, its report and its scoreboard.
#[derive(Debug)]
pub struct Finished {
    pub dir: PathBuf,
    pub report: Report,
    pub summary: Vec<String>,
    /// Whether the guard stopped it because the lab was interrupted.
    pub interrupted: bool,
}

/// Run a project's test files as `o` asks: `worker` is the command that starts the child (`stagehand unit-worker`),
/// which is given `--spec <file>`.
pub fn run(o: &Options, config: &Config, worker: Command) -> Result<Finished> {
    let project = Project::read(&o.root)?;
    let Some(section) = project.unit else {
        bail!("{} has no [unit] section", o.root.join("stagehand.toml").display());
    };
    let patterns = Patterns::new(&section)?;
    let mut files = if o.files.is_empty() {
        test_files(&o.root, &section.tests)?
    } else {
        o.files.iter().map(|f| f.canonicalize().with_context(|| display_path(f).into_owned())).collect::<Result<_>>()?
    };
    if let Some(only) = o.only.as_deref().filter(|s| !s.is_empty()) {
        files.retain(|f| display_name(&o.root, &f.canonicalize().unwrap_or_else(|_| f.clone())).contains(only));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut unique = Vec::new();
    for file in files {
        let file = file.canonicalize().with_context(|| display_path(&file).into_owned())?;
        if !file.is_file() {
            bail!("{} is not a file", display_path(&file));
        }
        if seen.insert(file.clone()) {
            unique.push(file);
        }
    }
    let files = unique;
    if files.is_empty() {
        bail!(
            "no test files to run (the globs {:?} matched none{})",
            section.tests,
            if o.only.is_some() { ", or --only kept none" } else { "" }
        );
    }
    let dir = lua::evidence_dir(&o.root, o.evidence.as_deref(), "unit")?;
    let log = dir.join("unit.log");
    let mut report = Report::new();
    let game = match section.environment {
        Environment::Kahlua2 => None,
        Environment::Pz => match lua::game_dir(o.game.as_deref()).and_then(|d| Ok(d.canonicalize()?)) {
            Ok(dir) => Some(dir),
            Err(e) => {
                report.checks.push(Check {
                    name: "unit".into(),
                    status: Status::NotRun,
                    detail: format!("the pz environment needs the game's install: {e:#}"),
                    seconds: 0.0,
                    log: None,
                });
                report.write(&dir)?;
                return Ok(Finished { dir, report, summary: Vec::new(), interrupted: false });
            }
        },
    };
    // The game's API, for the doubles: read once from the install's jar and handed to the child as a file.
    let api = if section.doubles {
        // No install is the machine's matter (NOT RUN); an install whose API cannot be read is a failure to report.
        let stop = |mut report: Report, status: Status, detail: String| -> Result<Finished> {
            report.checks.push(Check { name: "unit".into(), status, detail, seconds: 0.0, log: None });
            report.write(&dir)?;
            Ok(Finished { dir: dir.clone(), report, summary: Vec::new(), interrupted: false })
        };
        let jar = match lua::game_jar(o.game.as_deref()) {
            Ok(jar) => jar,
            Err(e) => return stop(report, Status::NotRun, format!("the doubles need the game's install: {e:#}")),
        };
        let api = match crate::game_api::Api::read(&jar) {
            Ok(api) => api,
            Err(e) => {
                let detail = format!("the game's API could not be read from {}: {e:#}", display_path(&jar));
                return stop(report, Status::Failed, detail);
            }
        };
        let (unchecked, outside) = api.unchecked();
        let mut said = format!(
            "stagehand: unit: the game's API: {} classes, {} globals, from {}",
            api.classes.len(),
            api.globals.len(),
            display_path(&jar)
        );
        if !unchecked.is_empty() {
            let outside: Vec<&str> = outside.into_iter().take(8).collect();
            said.push_str(&format!(
                "; {} unchecked (their doubles take any method), as {} cannot be read",
                unchecked.len(),
                outside.join(", ")
            ));
        }
        eprintln!("{said}");
        let path = dir.canonicalize()?.join("api.json");
        std::fs::write(&path, serde_json::to_string(&api)?)?;
        Some(path)
    } else {
        None
    };
    let limits = Limits::from_config(config)?;
    let workers = lua::workers(o.workers, &limits).min(files.len());
    let timeout_s = o.timeout_s.unwrap_or(section.timeout_s).max(1);
    let spec = worker::UnitSpec {
        environment: section.environment,
        game_dir: game,
        roots: lua::project_dirs(&o.root, &section.roots, "[unit] roots")?,
        files: files.clone(),
        args: section.args.iter().chain(&o.args).cloned().collect(),
        workers,
        timeout_s,
        instructions: o.instructions,
        memory_per_state: lua::memory_per_state(&limits, workers),
        api,
    };
    let spec_path = dir.canonicalize()?.join("spec.json");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec)? + "\n")?;
    let names: Vec<String> = files.iter().map(|f| display_name(&o.root, f)).collect();
    let files_dir = dir.join("files");
    std::fs::create_dir_all(&files_dir)?;

    // The files run from the project's root, as they do under Lua 5.1, so `package.path`'s templates are read from there.
    let mut command = worker;
    command.arg("--spec").arg(&spec_path).current_dir(&o.root);
    let stderr = dir.join("worker-stderr.log");
    let banner = |enforcement: &machine::Enforcement| {
        eprintln!(
            "stagehand: unit: {} file(s) on {workers} worker(s) in {} under {enforcement}; evidence in {}",
            files.len(),
            section.environment,
            dir.display()
        )
    };
    let reader = {
        let (log, files_dir, names, patterns) = (log.clone(), files_dir.clone(), names.clone(), patterns.clone());
        move |stdout| read_output(stdout, &log, &files_dir, &names, &patterns, timeout_s)
    };
    let started = std::time::Instant::now();
    let (outcome, collected) = lua::run_child(&command, &limits, o.deadline, &stderr, banner, || {}, reader)?;
    let seconds = started.elapsed().as_secs_f64();

    let mut interrupted = false;
    if let machine::Outcome::Stopped { stop, .. } = &outcome {
        interrupted = *stop == machine::Stop::Interrupted;
        report.checks.push(Check {
            name: "unit".into(),
            status: Status::Stopped,
            detail: format!("{stop} ({} of {} files finished)", collected.ends.len(), files.len()),
            seconds,
            log: Some(log.clone()),
        });
    } else if collected.ends.is_empty()
        && let machine::Outcome::Exited(status) = &outcome
        && !status.success()
    {
        report.checks.push(Check {
            name: "unit".into(),
            status: Status::NotRun,
            detail: format!(
                "its process ended with status {} before any file ran: {}",
                machine::guard::exit_code(status),
                lua::tail(&stderr, 5)
            ),
            seconds,
            log: Some(stderr.clone()),
        });
        report.write(&dir)?;
        return Ok(Finished { dir, report, summary: Vec::new(), interrupted: false });
    }
    let stopped = !report.checks.is_empty();
    let mut passed = 0;
    let mut failed = Vec::new();
    let nothing = Printed::default();
    for (index, name) in names.iter().enumerate() {
        let end = collected.ends.get(&index);
        let printed = collected.printed.get(&index).unwrap_or(&nothing);
        let (status, detail) = match (end, stopped, collected.log_errors.get(&index)) {
            (None, true, _) => (Status::Stopped, "the run was stopped before it finished".to_string()),
            (_, _, Some(e)) => (Status::Failed, format!("its log could not be written: {e}")),
            _ => judge_file(end, printed, &patterns, timeout_s),
        };
        if end.is_none() && status == Status::Failed {
            eprintln!("{:<8} {name} {detail}", status.word());
        }
        match status {
            Status::Passed => passed += 1,
            Status::Failed => failed.push(name.clone()),
            _ => {}
        }
        report.checks.push(Check {
            name: name.clone(),
            status,
            detail,
            seconds: end.map(|e| e.ms as f64 / 1000.0).unwrap_or(0.0),
            log: Some(file_log(&files_dir, index, name)),
        });
    }
    let mut problems: Vec<String> = collected.malformed.iter().map(|l| format!("an unreadable line: {l}")).collect();
    if let Some(e) = &collected.log_error {
        problems.push(format!("unit.log could not be written: {e}"));
    }
    if !problems.is_empty() {
        report.checks.push(Check {
            name: "unit".into(),
            status: Status::Failed,
            detail: problems.join("; "),
            seconds,
            log: Some(log.clone()),
        });
    }
    let mut summary =
        vec![format!("unit: {passed}/{} files passed in {} ({:.1} s)", names.len(), section.environment, seconds)];
    if !failed.is_empty() {
        summary.push(format!("unit: failed: {}", failed.join(", ")));
    }
    report.write(&dir)?;
    Ok(Finished { dir, report, summary, interrupted })
}

/// A file's name in the report: its path from the project's root, with `/` between its parts.
fn display_name(root: &Path, file: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    match file.strip_prefix(&root) {
        Ok(relative) => relative.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"),
        Err(_) => display_path(file).into_owned(),
    }
}

/// The log one file's output and error are kept in.
fn file_log(dir: &Path, index: usize, name: &str) -> PathBuf {
    let stem: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    dir.join(format!("{index:03}-{stem}.log"))
}

/// Read the child's output as it comes: every line into `unit.log`, each file's own into its log as it prints them
/// (nothing kept whole in memory), and each file's verdict said as it ends.
fn read_output(
    stdout: std::process::ChildStdout,
    log: &Path,
    files_dir: &Path,
    names: &[String],
    patterns: &Patterns,
    timeout_s: u64,
) -> Result<Collected> {
    let mut combined =
        LineWriter::new(std::fs::File::create(log).with_context(|| format!("create {}", log.display()))?);
    let mut collected = Collected::new(patterns.clone());
    let mut logs: HashMap<usize, BufWriter<std::fs::File>> = HashMap::new();
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end_matches(['\n', '\r']);
        if collected.log_error.is_none()
            && let Err(e) = writeln!(combined, "{line}")
        {
            collected.log_error = Some(e.to_string());
        }
        match collected.take(line) {
            Event::Line(index, text) => {
                let name = names.get(index).map(String::as_str).unwrap_or("?");
                if let Err(e) = file_log_writer(&mut logs, files_dir, index, name).and_then(|f| writeln!(f, "{text}")) {
                    collected.log_errors.entry(index).or_insert(e.to_string());
                }
            }
            Event::End(index) => {
                let name = names.get(index).map(String::as_str).unwrap_or("?");
                let end = collected.ends.get(&index).cloned();
                let written = file_log_writer(&mut logs, files_dir, index, name).and_then(|f| {
                    if let Some(end) = end.as_ref().filter(|e| !e.error.is_empty()) {
                        writeln!(f, "--- {}: {}", end.status, end.error)?;
                    }
                    f.flush()
                });
                logs.remove(&index);
                if let Err(e) = written {
                    collected.log_errors.entry(index).or_insert(e.to_string());
                }
                let nothing = Printed::default();
                let printed = collected.printed.get(&index).unwrap_or(&nothing);
                let (status, detail) = judge_file(end.as_ref(), printed, patterns, timeout_s);
                eprintln!("{:<8} {name} {detail}", status.word());
            }
            Event::Environment => {
                eprintln!("stagehand: unit: {}", collected.environment.as_deref().unwrap_or(""));
            }
            Event::Other => {}
        }
    }
    // A run the guard stopped leaves files unfinished: what they printed is kept.
    for (_, mut file) in logs {
        let _ = file.flush();
    }
    if let Err(e) = combined.flush()
        && collected.log_error.is_none()
    {
        collected.log_error = Some(e.to_string());
    }
    Ok(collected)
}

/// The writer of one file's log, made when the file first prints or ends.
fn file_log_writer<'a>(
    logs: &'a mut HashMap<usize, BufWriter<std::fs::File>>,
    dir: &Path,
    index: usize,
    name: &str,
) -> std::io::Result<&'a mut BufWriter<std::fs::File>> {
    use std::collections::hash_map::Entry;
    match logs.entry(index) {
        Entry::Occupied(entry) => Ok(entry.into_mut()),
        Entry::Vacant(entry) => Ok(entry.insert(BufWriter::new(std::fs::File::create(file_log(dir, index, name))?))),
    }
}

#[cfg(test)]
mod tests;
