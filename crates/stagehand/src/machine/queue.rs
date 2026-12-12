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
    /// Waiting for a turn, including the session startup turn. Older readers only know "line".
    #[serde(alias = "starting")]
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
    /// The profile it is held to and the memory it says it needs: with the limits of the moment, its gate.
    pub profile: Option<String>,
    pub need_gib: f64,
    /// A real game starting up needs the single boot permit as well as a heavy slot.
    #[serde(default)]
    pub session_boot: bool,
    /// When it last tried, its gate then, and what held it back.
    pub tried_unix: u64,
    pub wants_gib: f64,
    pub blocked: Blocked,
}

impl Waiter {
    /// Whether it could take a free slot now, its gate being `gate_gib`: it tries still and that much memory is
    /// available. (Its gate and whether its project is paused are the moment's to say, never its note's: a note
    /// written under other limits, or while paused, is stale.)
    pub fn could_start(&self, gate_gib: f64, available_gib: f64, now_unix: u64) -> bool {
        self.fresh(now_unix) && available_gib > gate_gib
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
        // Its lock file goes first, while still locked (the file closes after), then its note: a scan sees no lock
        // file, or a locked one whose note may be going (a ticket leaving), never an unlocked one it would take for a
        // dead waiter's.
        let _ = std::fs::remove_file(&self.lock_path);
        let _ = std::fs::remove_file(&self.note_path);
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

    /// Count a turn for `project`. Only projects still waiting keep their last turn: one that joins anew is placed by
    /// the turn count it joins at, which is later than any it had.
    pub fn serve(&mut self, project: &str, waiting: &[Waiter]) {
        self.turn += 1;
        self.served.retain(|p, _| waiting.iter().any(|w| &w.project.id == p));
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
    /// The waiters that could take a free slot now (each with its gate from `gate`), and `me` if given, in the order
    /// a free slot would go to them: turns rotate among these only, while every waiting run keeps its project's age.
    pub fn eligible(
        &self,
        served: &BTreeMap<String, u64>,
        gate: impl Fn(&Waiter) -> f64,
        available_gib: f64,
        now_unix: u64,
        me: Option<u64>,
    ) -> Vec<Waiter> {
        self.eligible_for_boot(served, gate, available_gib, now_unix, me, None)
    }

    /// As `eligible`, with the actual startup capacity when planning admissions: at most one session can be
    /// started, and queued sessions that cannot start do not spend their project's turn or block other work.
    pub(super) fn eligible_for_boot(
        &self,
        served: &BTreeMap<String, u64>,
        gate: impl Fn(&Waiter) -> f64,
        available_gib: f64,
        now_unix: u64,
        me: Option<u64>,
        boot_free: Option<bool>,
    ) -> Vec<Waiter> {
        let keep = |w: &Waiter| Some(w.seq) == me || w.could_start(gate(w), available_gib, now_unix);
        in_turn_among(self.waiting.clone(), served, keep, boot_free)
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

/// A path as a key: as written where it is text, else its bytes (two paths differing only in bytes that are not text
/// must never share a key).
fn key(path: &Path) -> String {
    match path.to_str() {
        Some(text) => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
        None => {
            let bytes = path.as_os_str().as_encoded_bytes();
            format!("bytes:{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
        }
    }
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
    let dir = resolved(dir);
    // As git reads them: a `.git` file's `gitdir: <path>`, and a `commondir` file, each to its end less its newline,
    // as the bytes they are (a path need not be text).
    let common_of = |gitdir: PathBuf| match read_path(&gitdir.join("commondir"), b"") {
        Some(c) => {
            if c.is_absolute() {
                c
            } else {
                gitdir.join(c)
            }
        }
        None => gitdir,
    };
    for d in dir.ancestors() {
        let git = d.join(".git");
        let common = if git.is_dir() {
            Some(common_of(git.clone()))
        } else if git.is_file() {
            // A linked worktree's gitdir names the common directory in its `commondir` file.
            read_path(&git, b"gitdir: ").map(|named| {
                let gitdir = if named.is_absolute() { named } else { d.join(named) };
                common_of(gitdir)
            })
        } else {
            None
        };
        if let Some(common) = common {
            let common = resolved(&common);
            // A repository's own `.git` is named by the folder it sits in; any other common directory by `d`.
            let name = if common.file_name().is_some_and(|n| n == ".git") {
                common.parent().map(shown).unwrap_or_else(|| shown(d))
            } else {
                shown(d)
            };
            return Project { id: key(&common), name };
        }
    }
    Project { id: key(&dir), name: shown(&dir) }
}

/// The path a git pointer file holds after `prefix`, less its trailing newline, as the bytes it is.
fn read_path(file: &Path, prefix: &[u8]) -> Option<PathBuf> {
    let bytes = std::fs::read(file).ok()?;
    let mut bytes = bytes.strip_prefix(prefix)?;
    while let Some(rest) = bytes.strip_suffix(b"\n").or_else(|| bytes.strip_suffix(b"\r")) {
        bytes = rest;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8(bytes.to_vec()).ok()?))
    }
}

/// A path resolved as far as it can be (links followed), else made absolute, the same way wherever it is asked.
pub fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_path_buf())
}

/// The project of the folder this process runs in.
pub fn this_project() -> Project {
    project_of(&std::env::current_dir().unwrap_or_default())
}

/// Every live waiter (tickets whose waiter has gone are cleared away). A line that cannot be read is an error, never
/// taken for empty.
pub(super) fn scan(run: &Path) -> Result<Vec<Waiter>> {
    let dir = queue_dir(run);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    let mut waiters = Vec::new();
    for entry in entries {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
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
        // A live ticket's note is written whole before it is locked: one gone is a ticket leaving, one that cannot be
        // read is an error.
        let text = match std::fs::read_to_string(&note) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", note.display())),
        };
        waiters.push(serde_json::from_str::<Waiter>(&text).with_context(|| format!("read {}", note.display()))?);
    }
    Ok(waiters)
}

/// Take a place at the end of the line, for a run labelled `label`, held to `profile` and needing `need_gib`.
pub(super) fn join(
    run: &Path,
    counters: &mut Counters,
    live: &[Waiter],
    launch: super::Launch<'_>,
    profile: Option<String>,
    need_gib: f64,
) -> Result<Ticket> {
    let dir = queue_dir(run);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    // Never a number a live ticket has, whatever happened to the counters.
    let seq = live.iter().map(|w| w.seq + 1).max().unwrap_or(0).max(counters.next_seq).max(1);
    counters.next_seq = seq + 1;
    counters.write(run)?;
    let (lock_path, note_path) = (dir.join(format!("{seq:012}.lock")), dir.join(format!("{seq:012}.json")));
    let now = now_unix();
    let waiter = Waiter {
        seq,
        pid: std::process::id(),
        program: launch.label().to_string(),
        project: this_project(),
        joined_turn: counters.turn,
        since_unix: now,
        profile,
        need_gib,
        session_boot: matches!(launch, super::Launch::Session),
        tried_unix: now,
        wants_gib: 0.0,
        blocked: Blocked::Line,
    };
    // The note first, whole, then the lock: a ticket seen locked always has its note.
    write_atomically(&note_path, &serde_json::to_string(&waiter)?)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    anyhow::ensure!(super::lock::try_hold(&lock)?, "{} is held by another process", lock_path.display());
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
    in_turn_among(waiters, served, |_| true, None)
}

/// [`in_turn`] over the waiters `keep` keeps, each project placed by the age of all its waiting runs.
fn in_turn_among(
    waiters: Vec<Waiter>,
    served: &BTreeMap<String, u64>,
    keep: impl Fn(&Waiter) -> bool,
    boot_free: Option<bool>,
) -> Vec<Waiter> {
    let mut place: BTreeMap<String, u64> = BTreeMap::new();
    for w in &waiters {
        let joined = place.entry(w.project.id.clone()).or_insert(u64::MAX);
        *joined = (*joined).min(w.joined_turn);
    }
    for (p, at) in place.iter_mut() {
        *at = served.get(p).copied().unwrap_or(0).max(*at);
    }
    let mut by_project: BTreeMap<String, Vec<Waiter>> = BTreeMap::new();
    for w in waiters.into_iter().filter(|w| keep(w) && (!w.session_boot || boot_free != Some(false))) {
        by_project.entry(w.project.id.clone()).or_default().push(w);
    }
    for runs in by_project.values_mut() {
        runs.sort_by_key(|w| std::cmp::Reverse(w.seq));
    }
    let mut turn = served.values().copied().chain(place.values().copied()).max().unwrap_or(0);
    let mut order = Vec::new();
    while let Some(project) = by_project
        .iter()
        .filter_map(|(p, runs)| runs.last().map(|w| (place[p], w.seq, p.clone())))
        .min()
        .map(|(_, _, p)| p)
    {
        let runs = by_project.get_mut(&project).expect("a project just found");
        let next = runs.pop().expect("a project with a run");
        if next.session_boot && boot_free == Some(true) {
            for remaining in by_project.values_mut() {
                remaining.retain(|w| !w.session_boot);
            }
        }
        order.push(next);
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

/// The projects paused now. A list that cannot be read is an error, never taken for none.
pub(super) fn paused(run: &Path) -> Result<Vec<Paused>> {
    let dir = paused_dir(run);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    let mut all = Vec::new();
    for entry in entries {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
        if path.extension().is_some_and(|x| x == "json") {
            let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
            all.push(serde_json::from_str::<Paused>(&text).with_context(|| format!("read {}", path.display()))?);
        }
    }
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
            profile: None,
            need_gib: 0.0,
            session_boot: false,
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
    fn only_waiters_that_could_start_stand_in_the_way_and_they_alone_take_turns() {
        // With 20 GiB available: A1 needs 38 (its gate), B1 has stopped trying (suspended), A2 and C1 could start; D1
        // is the run asking. A is the oldest project, then B, C, D.
        let gate = |w: &Waiter| if w.seq == 1 { 38.0 } else { 16.0 };
        let mut b1 = waiter(2, "B", 1);
        b1.tried_unix = 50;
        let line = Line {
            waiting: vec![waiter(1, "A", 0), waiter(3, "A", 0), b1, waiter(4, "C", 2), waiter(5, "D", 3)],
            passed_over: vec![],
        };
        // A1 cannot start, but A's place is its age: A2 goes first, so A1 does not spend A's turn; then C, then D.
        let order: Vec<u64> = line.eligible(&BTreeMap::new(), gate, 20.0, 100, Some(5)).iter().map(|w| w.seq).collect();
        assert_eq!(order, vec![3, 4, 5]);
        // A note written while its project was paused, or under other limits, is not what decides: the gate given is.
        let mut e = waiter(6, "E", 0);
        e.blocked = Blocked::Paused;
        e.wants_gib = 99.0;
        let line = Line { waiting: vec![e, waiter(7, "F", 0)], passed_over: vec![] };
        assert_eq!(line.eligible(&BTreeMap::new(), |_| 16.0, 20.0, 100, Some(7)).first().map(|w| w.seq), Some(6));
    }

    #[test]
    fn session_boot_waiters_neither_overtake_nor_spend_turns_they_cannot_take() {
        let mut a = waiter(1, "A", 0);
        let mut b = waiter(2, "B", 0);
        a.session_boot = true;
        b.session_boot = true;
        let line = Line { waiting: vec![a, b, waiter(3, "B", 0), waiter(4, "C", 0)], passed_over: vec![] };
        let order = |free| line.eligible_for_boot(&BTreeMap::new(), |_| 10.0, 18.0, 100, None, Some(free));
        // A gets the only potential boot; B's ordinary run can then use a different free slot.
        assert_eq!(seqs(&order(true)), [1, 3, 4]);
        // A live boot leaves the slots, and B's earned turn, available to non-session jobs.
        assert_eq!(seqs(&order(false)), [3, 4]);
    }

    #[test]
    fn history_is_kept_for_projects_still_waiting() {
        let mut counters = Counters::default();
        counters.serve("A", &[waiter(1, "B", 0)]);
        counters.serve("B", &[waiter(2, "C", 0)]);
        assert_eq!(counters.turn, 2);
        assert_eq!(counters.served, BTreeMap::from([("B".to_string(), 2)]), "A has no run waiting: forgotten");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn paths_that_differ_only_in_bytes_that_are_not_text_are_two_projects() {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (
            root.path().join(std::ffi::OsStr::from_bytes(b"repo\x80")),
            root.path().join(std::ffi::OsStr::from_bytes(b"repo\x81")),
        );
        for dir in [&a, &b] {
            std::fs::create_dir_all(dir.join(".git")).unwrap();
        }
        assert_ne!(project_of(&a).id, project_of(&b).id);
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
}
