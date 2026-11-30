//! The user's machine limits: `machine.toml` in the user's own configuration folder, never in a repository.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Every limit the lab keeps to on this machine. A file may set any part of it; what it leaves out keeps its default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub memory: Memory,
    pub cpu: Cpu,
    pub locks: Locks,
    pub enforce: Enforce,
    /// Named sets of limits a run may ask for by name (`stagehand hold --profile <name>`), each over the limits above.
    /// They live in the user's own file, so only the user can loosen the machine's limits for a kind of run.
    pub profiles: BTreeMap<String, Profile>,
}

/// Limits for one kind of run, each over the machine's own; what it leaves out is the machine's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub start_above_gib: Option<f64>,
    pub stop_below_gib: Option<f64>,
    pub kill_below_gib: Option<f64>,
    pub run_max_gib: Option<f64>,
    pub grace_s: Option<u64>,
    pub cores: Option<String>,
    pub nice: Option<i32>,
}

impl Profile {
    /// What it sets, as `status` shows it.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        let mut add = |name: &str, v: Option<String>| {
            if let Some(v) = v {
                parts.push(format!("{name} {v}"));
            }
        };
        add("start above", self.start_above_gib.map(|v| v.to_string()));
        add("stop below", self.stop_below_gib.map(|v| v.to_string()));
        add("kill below", self.kill_below_gib.map(|v| v.to_string()));
        add("cap", self.run_max_gib.map(|v| format!("{v} GiB")));
        add("grace", self.grace_s.map(|v| format!("{v} s")));
        add("cores", self.cores.clone());
        add("nice", self.nice.map(|v| v.to_string()));
        if parts.is_empty() { "the machine's own limits".into() } else { parts.join(", ") }
    }
}

/// The memory guards, in GiB of memory the operating system reports available (Linux's `MemAvailable`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Memory {
    /// A heavy run (a game session, a JVM tool) starts only above this.
    pub start_above_gib: f64,
    /// Below this, everything the lab started is stopped gently (asked to end, then killed after `grace_s`).
    pub stop_below_gib: f64,
    /// Below this, everything the lab started is killed at once.
    pub kill_below_gib: f64,
    /// The most one run (its whole process tree) may use; none by default.
    pub run_max_gib: Option<f64>,
    /// What a heavy run does when memory is short at its start: wait for it, or fail as not run.
    pub on_low: OnLow,
    /// How often the guard reads memory.
    pub poll_ms: u64,
    /// How long a gently stopped run is given to end before it is killed.
    pub grace_s: u64,
}

impl Default for Memory {
    fn default() -> Self {
        Memory {
            start_above_gib: 14.0,
            stop_below_gib: 8.0,
            kill_below_gib: 5.0,
            run_max_gib: None,
            on_low: OnLow::Wait,
            poll_ms: 1000,
            grace_s: 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnLow {
    Wait,
    Fail,
}

/// The CPUs the lab's processes are kept to, and at what priority.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cpu {
    /// Logical CPUs, as `0,1`, `2-3` or both forms together.
    pub cores: String,
    /// Unix niceness (19 is the lowest priority).
    pub nice: i32,
}

impl Default for Cpu {
    fn default() -> Self {
        Cpu { cores: "0,1".into(), nice: 19 }
    }
}

/// The machine-wide lock: how many heavy runs at once, and other projects' lock files to honour as well.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Locks {
    pub heavy_slots: u32,
    /// Lock files other tools take with `flock` (or `LockFileEx`): a heavy run takes them too.
    pub extra: Vec<PathBuf>,
}

impl Default for Locks {
    fn default() -> Self {
        Locks { heavy_slots: 1, extra: Vec::new() }
    }
}

/// How hard the limits are held: `auto` uses the strongest mechanism the platform has (a systemd scope, a
/// cgroup, a job object), `soft` only the lab's own watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Enforce {
    #[default]
    Auto,
    Soft,
}

/// Where the user's `machine.toml` is: `$STAGEHAND_MACHINE`, else the platform's own configuration folder.
pub fn config_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("STAGEHAND_MACHINE") {
        return Some(PathBuf::from(path));
    }
    config_dir().map(|dir| dir.join("stagehand").join("machine.toml"))
}

fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(PathBuf::from)
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }
}

impl Config {
    /// The user's configuration and the file it came from (`None`: no file, the defaults).
    pub fn load() -> Result<(Config, Option<PathBuf>)> {
        match config_path() {
            Some(path) if path.is_file() => Ok((Config::read(&path)?, Some(path))),
            _ => Ok((Config::default(), None)),
        }
    }

    pub fn read(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let config: Config = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        config.validate().with_context(|| format!("check {}", path.display()))?;
        Ok(config)
    }

    /// The limits with the profile `name` laid over them.
    pub fn with_profile(&self, name: &str) -> Result<Config> {
        let Some(p) = self.profiles.get(name) else {
            let known: Vec<&str> = self.profiles.keys().map(String::as_str).collect();
            bail!(
                "no profile `{name}` in the machine's configuration (it has {})",
                if known.is_empty() { "none".to_string() } else { known.join(", ") }
            );
        };
        let mut c = self.clone();
        let m = &mut c.memory;
        m.start_above_gib = p.start_above_gib.unwrap_or(m.start_above_gib);
        m.stop_below_gib = p.stop_below_gib.unwrap_or(m.stop_below_gib);
        m.kill_below_gib = p.kill_below_gib.unwrap_or(m.kill_below_gib);
        m.run_max_gib = p.run_max_gib.or(m.run_max_gib);
        m.grace_s = p.grace_s.unwrap_or(m.grace_s);
        if let Some(cores) = &p.cores {
            c.cpu.cores = cores.clone();
        }
        c.cpu.nice = p.nice.unwrap_or(c.cpu.nice);
        Ok(c)
    }

    /// Check the limits, and every profile laid over them.
    pub fn validate(&self) -> Result<()> {
        self.validate_limits()?;
        for name in self.profiles.keys() {
            self.with_profile(name)?.validate_limits().with_context(|| format!("profile `{name}`"))?;
        }
        Ok(())
    }

    fn validate_limits(&self) -> Result<()> {
        let m = &self.memory;
        for (name, v) in [
            ("start_above_gib", m.start_above_gib),
            ("stop_below_gib", m.stop_below_gib),
            ("kill_below_gib", m.kill_below_gib),
        ] {
            if !(v.is_finite() && v >= 0.0) {
                bail!("memory.{name} must be a number of GiB, 0 or more");
            }
        }
        if m.kill_below_gib > m.stop_below_gib || m.stop_below_gib > m.start_above_gib {
            bail!(
                "memory thresholds must keep kill_below_gib <= stop_below_gib <= start_above_gib (they are {}, {}, {})",
                m.kill_below_gib,
                m.stop_below_gib,
                m.start_above_gib
            );
        }
        if let Some(max) = m.run_max_gib
            && !(max.is_finite() && max > 0.0)
        {
            bail!("memory.run_max_gib must be above 0");
        }
        if m.poll_ms < 100 {
            bail!("memory.poll_ms must be at least 100");
        }
        parse_cores(&self.cpu.cores)?;
        if !(-20..=19).contains(&self.cpu.nice) {
            bail!("cpu.nice must be between -20 and 19");
        }
        if self.locks.heavy_slots == 0 {
            bail!("locks.heavy_slots must be at least 1");
        }
        Ok(())
    }
}

/// The CPUs a list such as `0,1`, `2-3` or `0,4-5` names, in order, each once.
pub fn parse_cores(text: &str) -> Result<Vec<usize>> {
    let mut cores = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (part, part),
        };
        let (a, b): (usize, usize) = (
            a.parse().with_context(|| format!("cpu.cores: `{part}` is not a CPU number or range"))?,
            b.parse().with_context(|| format!("cpu.cores: `{part}` is not a CPU number or range"))?,
        );
        if b < a {
            bail!("cpu.cores: `{part}` runs backwards");
        }
        for c in a..=b {
            if !cores.contains(&c) {
                cores.push(c);
            }
        }
    }
    if cores.is_empty() {
        bail!("cpu.cores names no CPU");
    }
    Ok(cores)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_lists_read_as_written() {
        assert_eq!(parse_cores("0,1").unwrap(), vec![0, 1]);
        assert_eq!(parse_cores("2-3").unwrap(), vec![2, 3]);
        assert_eq!(parse_cores("0, 4-6,4").unwrap(), vec![0, 4, 5, 6]);
        assert!(parse_cores("3-1").is_err());
        assert!(parse_cores("").is_err());
        assert!(parse_cores("a").is_err());
    }

    #[test]
    fn a_file_sets_only_what_it_names_and_must_keep_the_thresholds_in_order() {
        let c: Config = toml::from_str("[memory]\nstart_above_gib = 20\n").unwrap();
        assert_eq!(c.memory.start_above_gib, 20.0);
        assert_eq!(c.memory.stop_below_gib, 8.0);
        assert_eq!(c.cpu.cores, "0,1");
        c.validate().unwrap();
        let bad: Config = toml::from_str("[memory]\nstop_below_gib = 15\n").unwrap();
        assert!(bad.validate().is_err(), "stop below 15 is above the start at 14");
        assert!(toml::from_str::<Config>("[memory]\nstart_above = 20\n").is_err(), "unknown keys are refused");
    }

    #[test]
    fn a_profile_lays_its_own_limits_over_the_machines() {
        let c: Config = toml::from_str(
            "[memory]\ngrace_s = 5\n[profiles.arena]\nstart_above_gib = 6\nstop_below_gib = 3\nkill_below_gib = 3\ncores = \"2-3\"\n",
        )
        .unwrap();
        c.validate().unwrap();
        let arena = c.with_profile("arena").unwrap();
        assert_eq!(
            (arena.memory.start_above_gib, arena.memory.stop_below_gib, arena.memory.kill_below_gib),
            (6.0, 3.0, 3.0)
        );
        assert_eq!((arena.memory.grace_s, arena.cpu.cores.as_str(), arena.cpu.nice), (5, "2-3", 19));
        assert!(c.with_profile("other").unwrap_err().to_string().contains("it has arena"));
        let bad: Config = toml::from_str("[profiles.bad]\nstop_below_gib = 20\n").unwrap();
        assert!(format!("{:#}", bad.validate().unwrap_err()).contains("profile `bad`"));
    }
}
