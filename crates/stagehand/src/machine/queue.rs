//! The line heavy runs wait in, whose turn it is, and the projects paused.
//!
//! A heavy run that has not yet been let in holds a ticket in the lock folder's `queue`: a lock file it keeps locked
//! while it waits (so a waiter that dies leaves the line by itself, however it dies) and a note beside it saying who it
//! is and what held it back at its last try. Runs take turns by project: a project's place is the later of its last
//! turn and the moment it began waiting, both counted on one ordinal that only admission moves, and a project's own
//! runs go in the order they came. A project is a repository (all its worktrees are one, as git's common directory
//! says), or the folder a run started in outside of one. A paused project keeps its place but is passed over.
//!
//! Everything here is read and changed under the admission lock (`lock.rs`), which makes each change one step.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

/// A waiter that has not tried for this long (stopped, say, or hung) is passed over until it tries again; it keeps its
/// place. Waiters try twice a second.
pub const FRESH_S: u64 = 10;

/// A project: its identity (git's common directory, resolved, or the folder itself) and the name it is shown by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
}

/// What held a waiter back at its last try.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Blocked {
    /// No heavy slot was free.
    Slots,
    /// Runs ahead of it in turn could start.
    Line,
    /// Too little memory was available for it.
    Memory,
    /// Its project is paused.
    Paused,
}

/// A run waiting in line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiter {
    /// Its place in arrival order.
    pub seq: u64,
    pub pid: u32,
    /// The program it runs (its name only: what a waiter runs is its own business).
    pub program: String,
    pub project: Project,
    /// The turn count when it joined.
    pub joined_turn: u64,
    pub since_unix: u64,
    /// When it last tried, and the memory it needs available to start (its gate then).
    pub tried_unix: u64,
    pub wants_gib: f64,
    pub blocked: Blocked,
}

impl Waiter {
    /// Whether it could take a free slot now: it tries still, its project is not paused, and the memory it needs is
    /// available.
    pub fn could_start(&self, available_gib: f64, now_unix: u64) -> bool {
        self.fresh(now_unix) && self.blocked != Blocked::Paused && available_gib > self.wants_gib
    }

    /// Whether it tries still (stopped or hung waiters do not).
    pub fn fresh(&self, now_unix: u64) -> bool {
        now_unix.saturating_sub(self.tried_unix) <= FRESH_S
    }
}

/// A run's place in line, held while it waits; dropping it leaves the line.
pub struct Ticket {
    pub waiter: Waiter,
    lock_path: PathBuf,
    note_path: PathBuf,
    _lock: File,
}

impl Ticket {
    /// Say what held it back at this try.
    pub(super) fn tried(&mut self, wants_gib: f64, blocked: Blocked) -> Result<()> {
        self.waiter.tried_unix = now_unix();
        self.waiter.wants_gib = wants_gib;
        self.waiter.blocked = blocked;
        write_atomically(&self.note_path, &serde_json::to_string(&self.waiter)?)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        // Removed while still locked (the file closes after), so no one sees it unlocked and takes it for a dead
        // waiter's.
        let _ = std::fs::remove_file(&self.note_path);
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// The line's counters: the next ticket number, the turn count, and each project's last turn.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Counters {
    pub next_seq: u64,
    pub turn: u64,
    pub served: BTreeMap<String, u64>,
}

impl Counters {
    pub fn read(run: &Path) -> Counters {
        std::fs::read_to_string(queue_dir(run).join("counters.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn write(&self, run: &Path) -> Result<()> {
        let dir = queue_dir(run);
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        write_atomically(&dir.join("counters.json"), &serde_json::to_string(self)?)
    }

    /// Count a turn for `project`.
    pub fn serve(&mut self, project: &str) {
        self.turn += 1;
        self.served.insert(project.to_string(), self.turn);
    }
}

/// The runs waiting: those to be let in, in turn, and those of paused projects, passed over.
#[derive(Debug, Clone, Default)]
pub struct Line {
    pub waiting: Vec<Waiter>,
    pub passed_over: Vec<Waiter>,
}

impl Line {
    /// The waiters ahead of ticket `seq` that could take a free slot now.
    pub fn in_the_way(&self, seq: u64, available_gib: f64, now_unix: u64) -> Vec<&Waiter> {
        self.waiting.iter().take_while(|w| w.seq != seq).filter(|w| w.could_start(available_gib, now_unix)).collect()
    }

    /// The first waiter in turn that still tries: whose project a slot would next go to.
    pub fn next_fresh(&self, now_unix: u64) -> Option<&Waiter> {
        self.waiting.iter().find(|w| w.fresh(now_unix))
    }
}

/// A paused project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Paused {
    pub project: Project,
    pub since_unix: u64,
}

fn queue_dir(run: &Path) -> PathBuf {
    run.join("queue")
}

fn paused_dir(run: &Path) -> PathBuf {
    run.join("paused")
}

pub(super) fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Write `text` to `path` whole or not at all (a reader never sees half a note).
fn write_atomically(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, format!("{text}\n")).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("write {}", path.display()))
}

/// How a path is shown: as written, without Windows' `\\?\` prefix.
fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(text)
}

/// The project a run started in `dir` belongs to: the repository it is in, named by git's common directory (every
/// worktree of a repository shares one; a submodule, or a repository with its `.git` kept elsewhere, has its own),
/// else `dir` itself.
pub fn project_of(dir: &Path) -> Project {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    for d in dir.ancestors() {
        let git = d.join(".git");
        let common = if git.is_dir() {
            Some(git.clone())
        } else if git.is_file() {
            // `gitdir: <path>`; a linked worktree's gitdir names the common directory in its `commondir` file.
            std::fs::read_to_string(&git).ok().and_then(|text| {
                let named = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
                let gitdir = if named.is_absolute() { named } else { d.join(named) };
                let common = match std::fs::read_to_string(gitdir.join("commondir")) {
                    Ok(c) => {
                        let c = PathBuf::from(c.trim());
                        if c.is_absolute() { c } else { gitdir.join(c) }
                    }
                    Err(_) => gitdir,
                };
                Some(common)
            })
        } else {
            None
        };
        if let Some(common) = common {
            let common = common.canonicalize().unwrap_or(common);
            // A repository's own `.git` is named by the folder it sits in; any other common directory by `d`.
            let name = if common.file_name().is_some_and(|n| n == ".git") {
                common.parent().map(shown).unwrap_or_else(|| shown(d))
            } else {
                shown(d)
            };
            return Project { id: shown(&common), name };
        }
    }
    Project { id: shown(&dir), name: shown(&dir) }
}

/// The project of the folder this process runs in.
pub fn this_project() -> Project {
    project_of(&std::env::current_dir().unwrap_or_default())
}

/// The program a command runs: its first word's file name.
fn program_of(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or_default();
    Path::new(first).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| first.to_string())
}

/// Every live waiter (tickets whose waiter has gone are cleared away).
pub(super) fn scan(run: &Path) -> Result<Vec<Waiter>> {
    let dir = queue_dir(run);
    let mut waiters = Vec::new();
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "lock") {
            continue;
        }
        let note = path.with_extension("json");
        // (A ticket being removed can no longer be opened on Windows: it is leaving.)
        let Ok(file) = File::open(&path) else { continue };
        if super::lock::try_hold(&file)? {
            // No one holds it: its waiter has gone.
            let _ = std::fs::remove_file(&note);
            let _ = std::fs::remove_file(&path);
            let _ = file.unlock();
            continue;
        }
        if let Some(w) = std::fs::read_to_string(&note).ok().and_then(|t| serde_json::from_str::<Waiter>(&t).ok()) {
            waiters.push(w);
        }
    }
    Ok(waiters)
}

/// Take a place at the end of the line.
pub(super) fn join(run: &Path, counters: &mut Counters, live: &[Waiter], command: &str) -> Result<Ticket> {
    let dir = queue_dir(run);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    // Never a number a live ticket has, whatever happened to the counters.
    let seq = live.iter().map(|w| w.seq + 1).max().unwrap_or(0).max(counters.next_seq).max(1);
    counters.next_seq = seq + 1;
    counters.write(run)?;
    let (lock_path, note_path) = (dir.join(format!("{seq:012}.lock")), dir.join(format!("{seq:012}.json")));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    anyhow::ensure!(super::lock::try_hold(&lock)?, "{} is held by another process", lock_path.display());
    let now = now_unix();
    let waiter = Waiter {
        seq,
        pid: std::process::id(),
        program: program_of(command),
        project: this_project(),
        joined_turn: counters.turn,
        since_unix: now,
        tried_unix: now,
        wants_gib: 0.0,
        blocked: Blocked::Line,
    };
    write_atomically(&note_path, &serde_json::to_string(&waiter)?)?;
    Ok(Ticket { waiter, lock_path, note_path, _lock: lock })
}

/// The live waiters, in turn, apart from those of paused projects.
pub(super) fn line_of(live: Vec<Waiter>, counters: &Counters, paused: &[Paused]) -> Line {
    let paused: Vec<&str> = paused.iter().map(|p| p.project.id.as_str()).collect();
    let (mut passed_over, waiting): (Vec<Waiter>, Vec<Waiter>) =
        live.into_iter().partition(|w| paused.contains(&w.project.id.as_str()));
    passed_over.sort_by_key(|w| w.seq);
    Line { waiting: in_turn(waiting, &counters.served), passed_over }
}

/// `waiters` in the order they are let in. A project's place is the later of its last turn and the turn count when its
/// oldest waiting run joined (so a project that began waiting long ago goes before one that began just now, and one just
/// served goes behind the others); a project takes one turn at a time, and its own runs go in the order they came.
pub fn in_turn(waiters: Vec<Waiter>, served: &BTreeMap<String, u64>) -> Vec<Waiter> {
    let mut by_project: BTreeMap<String, Vec<Waiter>> = BTreeMap::new();
    for w in waiters {
        by_project.entry(w.project.id.clone()).or_default().push(w);
    }
    for runs in by_project.values_mut() {
        runs.sort_by_key(|w| std::cmp::Reverse(w.seq));
    }
    let mut place: BTreeMap<String, u64> = by_project
        .iter()
        .map(|(p, runs)| {
            let joined = runs.iter().map(|w| w.joined_turn).min().unwrap_or(0);
            (p.clone(), served.get(p).copied().unwrap_or(0).max(joined))
        })
        .collect();
    let mut turn = served.values().copied().chain(place.values().copied()).max().unwrap_or(0);
    let mut order = Vec::new();
    while let Some(project) = by_project
        .iter()
        .filter_map(|(p, runs)| runs.last().map(|w| (place[p], w.seq, p.clone())))
        .min()
        .map(|(_, _, p)| p)
    {
        let runs = by_project.get_mut(&project).expect("a project just found");
        order.push(runs.pop().expect("a project with a run"));
        turn += 1;
        place.insert(project, turn);
    }
    order
}

fn paused_path(run: &Path, project: &Project) -> PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(project.id.as_bytes());
    let name: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    paused_dir(run).join(format!("{name}.json"))
}

/// Pause `project` (under the admission lock): its waiting runs keep their place but are passed over, and its new heavy
/// runs wait, until it is resumed. Its running runs go on. Pausing a paused project changes nothing.
pub(super) fn pause_held(run: &Path, project: &Project) -> Result<()> {
    let dir = paused_dir(run);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    if paused(run)?.iter().any(|p| p.project.id == project.id) {
        return Ok(());
    }
    let note = Paused { project: project.clone(), since_unix: now_unix() };
    write_atomically(&paused_path(run, project), &serde_json::to_string(&note)?)
}

/// Resume `project` (under the admission lock); whether it was paused.
pub(super) fn resume_held(run: &Path, project: &Project) -> Result<bool> {
    match std::fs::remove_file(paused_path(run, project)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).context("resume"),
    }
}

/// The projects paused now.
pub(super) fn paused(run: &Path) -> Result<Vec<Paused>> {
    let mut all: Vec<Paused> = std::fs::read_dir(paused_dir(run))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    all.sort_by(|a: &Paused, b: &Paused| a.project.name.cmp(&b.project.name));
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiter(seq: u64, project: &str, joined_turn: u64) -> Waiter {
        Waiter {
            seq,
            pid: 1,
            program: String::new(),
            project: Project { id: project.into(), name: project.into() },
            joined_turn,
            since_unix: 0,
            tried_unix: 100,
            wants_gib: 10.0,
            blocked: Blocked::Slots,
        }
    }

    fn seqs(order: &[Waiter]) -> Vec<u64> {
        order.iter().map(|w| w.seq).collect()
    }

    #[test]
    fn projects_take_turns_and_a_projects_own_runs_keep_their_order() {
        // kahlua-rs queued four runs before SecondNature and BetterChat queued one each, all at turn 0: one of
        // kahlua-rs's, then the others in the order they came, then kahlua-rs's other three.
        let line = vec![
            waiter(1, "kahlua-rs", 0),
            waiter(2, "kahlua-rs", 0),
            waiter(3, "kahlua-rs", 0),
            waiter(4, "kahlua-rs", 0),
            waiter(5, "SecondNature", 0),
            waiter(6, "BetterChat", 0),
        ];
        assert_eq!(seqs(&in_turn(line.clone(), &BTreeMap::new())), vec![1, 5, 6, 2, 3, 4]);
        // Served at turn 7 (BetterChat at 3), kahlua-rs goes after those served before it.
        let served = BTreeMap::from([("kahlua-rs".to_string(), 7), ("BetterChat".to_string(), 3)]);
        assert_eq!(seqs(&in_turn(line, &served)), vec![5, 6, 1, 2, 3, 4]);
    }

    #[test]
    fn a_project_that_began_waiting_long_ago_is_not_passed_by_newcomers() {
        // A was last served at turn 100 and has waited since; B and C begin waiting at turns 105 and 106. A goes first:
        // newcomers queue behind those already waiting, whenever these were last served.
        let line = vec![waiter(1, "A", 50), waiter(2, "B", 105), waiter(3, "C", 106)];
        let served = BTreeMap::from([("A".to_string(), 100)]);
        assert_eq!(seqs(&in_turn(line, &served)), vec![1, 2, 3]);
        // Two of A's runs served one after the other keep the count straight: A7, then B9, then A8.
        let line = vec![waiter(7, "A", 0), waiter(8, "A", 0), waiter(9, "B", 0)];
        let served = BTreeMap::from([("A".to_string(), 4), ("B".to_string(), 4)]);
        assert_eq!(seqs(&in_turn(line, &served)), vec![7, 9, 8]);
    }

    #[test]
    fn only_waiters_that_could_start_stand_in_the_way() {
        // A needs 21 GiB with 20 available; B has stopped trying (suspended); C could start: only C is in D's way.
        let mut a = waiter(1, "A", 0);
        a.wants_gib = 21.0;
        let mut b = waiter(2, "B", 0);
        b.tried_unix = 50;
        let c = waiter(3, "C", 0);
        let d = waiter(4, "D", 0);
        let line = Line { waiting: vec![a, b, c, d], passed_over: vec![] };
        assert_eq!(line.in_the_way(4, 20.0, 100).iter().map(|w| w.seq).collect::<Vec<_>>(), vec![3]);
        assert_eq!(line.next_fresh(100).map(|w| w.seq), Some(1), "A still tries: a slot freed goes its way first");
    }

    #[test]
    fn every_worktree_of_a_repository_is_one_project_and_a_submodule_its_own() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let repo = root.join("BetterChat");
        std::fs::create_dir_all(repo.join(".git/worktrees/agent-a")).unwrap();
        std::fs::write(repo.join(".git/worktrees/agent-a/commondir"), "../..\n").unwrap();
        let worktree = repo.join(".claude/worktrees/agent-a");
        std::fs::create_dir_all(worktree.join("tests")).unwrap();
        // Linked by a relative path, as `git worktree add --relative-paths` writes it.
        std::fs::write(worktree.join(".git"), "gitdir: ../../../.git/worktrees/agent-a\n").unwrap();
        let main = project_of(&repo.join("mods"));
        assert_eq!(main, Project { id: shown(&repo.join(".git")), name: shown(&repo) });
        assert_eq!(project_of(&worktree.join("tests")), main);
        // A submodule, whose git directory lives in its superproject's `.git/modules`, is a project of its own.
        std::fs::create_dir_all(repo.join(".git/modules/lib")).unwrap();
        std::fs::create_dir_all(repo.join("lib/src")).unwrap();
        std::fs::write(repo.join("lib/.git"), "gitdir: ../.git/modules/lib\n").unwrap();
        let lib = project_of(&repo.join("lib/src"));
        assert_eq!(lib, Project { id: shown(&repo.join(".git/modules/lib")), name: shown(&repo.join("lib")) });
        // Another repository beside it is another project. (Outside any repository a run's own folder is its project,
        // which a test cannot show where some folder above the temporary one, `/tmp` or a home kept as a repository,
        // is one.)
        let other = root.join("SecondNature");
        std::fs::create_dir_all(other.join(".git")).unwrap();
        std::fs::create_dir_all(other.join("mods/x")).unwrap();
        assert_eq!(project_of(&other.join("mods/x")).name, shown(&other));
    }

    #[test]
    fn a_waiter_shows_only_the_program_it_runs() {
        assert_eq!(program_of("/usr/bin/java -Xmx3g -cp secret.jar Main"), "java");
        assert_eq!(program_of("session .lab/r1"), "session");
    }
}
