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

    /// `root` and every process descended from it, with each one's resident memory in bytes.
    pub fn tree(&mut self, root: u32) -> BTreeMap<u32, u64> {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (pid, process) in self.system.processes() {
            if let Some(parent) = process.parent() {
                children.entry(parent.as_u32()).or_default().push(pid.as_u32());
            }
        }
        let mut out = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if let Some(p) = self.system.process(Pid::from_u32(pid)) {
                out.insert(pid, p.memory());
            }
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids);
            }
        }
        out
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
