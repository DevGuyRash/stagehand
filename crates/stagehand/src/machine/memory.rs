//! Reading memory, and the process tree of a run, the same way on Linux, macOS and Windows.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

pub const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

pub struct Probe {
    system: System,
    /// `$STAGEHAND_AVAILABLE_FILE`: a file holding the GiB available, read instead of the machine's own figure. It
    /// is there to rehearse the guards (the lab's own tests set it); nothing else should.
    rehearsal: Option<PathBuf>,
}

impl Default for Probe {
    fn default() -> Self {
        Self::new()
    }
}

impl Probe {
    pub fn new() -> Probe {
        Probe { system: System::new(), rehearsal: std::env::var_os("STAGEHAND_AVAILABLE_FILE").map(PathBuf::from) }
    }

    /// GiB of memory available now (on Linux, `MemAvailable`).
    pub fn available_gib(&mut self) -> f64 {
        if let Some(path) = &self.rehearsal
            && let Some(v) = std::fs::read_to_string(path).ok().and_then(|t| t.trim().parse::<f64>().ok())
        {
            return v;
        }
        self.system.refresh_memory();
        self.system.available_memory() as f64 / GIB
    }

    /// `root` and its descendants for signal discovery. On Linux this includes task IDs.
    pub fn tree(&mut self, root: u32) -> BTreeMap<u32, u64> {
        self.refresh_forest([root], ProcessRefreshKind::nothing().with_memory())
    }

    /// Sum-cap accounting uses one process-table refresh and counts each process just once across all roots.
    /// Linux task RSS repeats the same address space, so exclude tasks. Different processes can still share pages.
    pub(crate) fn process_residents(&mut self, roots: impl IntoIterator<Item = u32>) -> BTreeMap<u32, u64> {
        self.refresh_forest(roots, ProcessRefreshKind::nothing().with_memory().without_tasks())
    }

    fn refresh_forest(
        &mut self,
        roots: impl IntoIterator<Item = u32>,
        refresh: ProcessRefreshKind,
    ) -> BTreeMap<u32, u64> {
        let mut roots = roots.into_iter().peekable();
        if roots.peek().is_none() {
            return BTreeMap::new();
        }
        self.system.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (pid, process) in self.system.processes() {
            if let Some(parent) = process.parent() {
                children.entry(parent.as_u32()).or_default().push(pid.as_u32());
            }
        }
        collect_forest(roots, &children, |pid| self.system.process(Pid::from_u32(pid)).map(|p| p.memory()))
    }

    /// Kill every process of `root`'s tree (where no process group does it: Windows).
    #[cfg(not(unix))]
    pub fn kill_tree(&mut self, root: u32) {
        let pids: Vec<u32> = self.tree(root).into_keys().collect();
        for pid in pids.into_iter().rev() {
            if let Some(p) = self.system.process(Pid::from_u32(pid)) {
                p.kill();
            }
        }
    }
}

fn collect_forest(
    roots: impl IntoIterator<Item = u32>,
    children: &BTreeMap<u32, Vec<u32>>,
    mut rss: impl FnMut(u32) -> Option<u64>,
) -> BTreeMap<u32, u64> {
    let mut out = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<_> = roots.into_iter().collect();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(bytes) = rss(pid) {
            out.insert(pid, bytes);
        }
        if let Some(kids) = children.get(&pid) {
            stack.extend(kids);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_roots_use_the_same_footprint_and_a_nested_root_is_not_charged_twice() {
        let links = BTreeMap::from([(10, vec![11, 12]), (11, vec![13]), (20, vec![21]), (99, vec![100])]);
        let memory = BTreeMap::from([(10, 10), (11, 20), (12, 30), (13, 40), (20, 50), (21, 60), (100, 1_000)]);
        let mut reads = BTreeMap::new();
        let census = collect_forest([10, 11, 20, 10, 404], &links, |pid| {
            *reads.entry(pid).or_insert(0) += 1;
            memory.get(&pid).copied()
        });
        assert_eq!(census.values().sum::<u64>(), 210);
        assert_eq!(census.into_keys().collect::<Vec<_>>(), [10, 11, 12, 13, 20, 21]);
        assert_eq!(reads, BTreeMap::from([(10, 1), (11, 1), (12, 1), (13, 1), (20, 1), (21, 1), (404, 1)]));
    }

    #[test]
    fn an_empty_union_has_no_reads_and_a_missing_leader_does_not_hide_sampled_descendants() {
        let links = BTreeMap::from([(10, vec![11]), (11, vec![12]), (12, vec![11])]);
        assert!(collect_forest([], &links, |_| panic!("no PID should be read")).is_empty());
        assert_eq!(collect_forest([10], &links, |pid| (pid != 10).then_some(5)), BTreeMap::from([(11, 5), (12, 5)]));
    }
}
