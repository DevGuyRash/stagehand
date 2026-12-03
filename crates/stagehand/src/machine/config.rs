//! The user's machine limits: `machine.toml` in the user's own configuration folder, never in a repository. What the
//! file leaves out comes from the machine itself (its memory and its logical CPUs), so the same defaults suit a
//! laptop and a workstation alike, on any operating system; times of day may loosen or tighten them (`[[schedule]]`).

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Shares of the machine's memory the default thresholds are: a heavy run starts above a quarter free, everything is
/// stopped below an eighth and killed below a twelfth.
const START_SHARE: f64 = 0.25;
const STOP_SHARE: f64 = 0.125;
const KILL_SHARE: f64 = 1.0 / 12.0;

/// The most CPUs a list may name and the most heavy slots a file may give: far beyond any desktop, so a typo cannot
/// make stagehand walk millions of CPUs or lock files.
pub const MOST_CPUS: usize = 4096;
pub const MOST_SLOTS: u32 = 64;

/// What the defaults are made from.
#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    /// The machine's memory, in GiB.
    pub memory_gib: f64,
    /// The logical CPUs this process may run on, lowest first: all of the machine's, unless whoever started stagehand
    /// kept it to fewer (an affinity such as `taskset`'s, a cgroup's cpuset, a Windows job), which its runs then keep to.
    pub cpus: Vec<usize>,
}

impl Machine {
    /// This machine, read once. `$STAGEHAND_MACHINE_GIB` and `$STAGEHAND_MACHINE_CPUS` (a count: CPUs 0 to N-1) stand
    /// in for it, to rehearse the defaults (the lab's own tests set them); nothing else should.
    pub fn current() -> &'static Machine {
        static CURRENT: OnceLock<Machine> = OnceLock::new();
        CURRENT.get_or_init(|| {
            let given = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string());
            let memory_gib = given("STAGEHAND_MACHINE_GIB")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.0);
            let cpus = given("STAGEHAND_MACHINE_CPUS")
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|v| (1..=MOST_CPUS).contains(v))
                .map(|n| (0..n).collect());
            Machine {
                memory_gib: memory_gib.unwrap_or_else(|| {
                    let mut system = sysinfo::System::new();
                    system.refresh_memory();
                    system.total_memory() as f64 / super::memory::GIB
                }),
                cpus: cpus.unwrap_or_else(allowed_cpus),
            }
        })
    }
}

/// The CPUs this process may run on: its affinity on Linux (which a cgroup's cpuset narrows too) and Windows (within
/// its processor group), every logical CPU on macOS, which has no affinity.
fn allowed_cpus() -> Vec<usize> {
    #[cfg(target_os = "linux")]
    {
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) } == 0 {
            let ids: Vec<usize> =
                (0..libc::CPU_SETSIZE as usize).filter(|&c| unsafe { libc::CPU_ISSET(c, &set) }).collect();
            if !ids.is_empty() {
                return ids;
            }
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
        let (mut process, mut system) = (0usize, 0usize);
        if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0 {
            let ids: Vec<usize> = (0..usize::BITS as usize).filter(|c| (process >> c) & 1 == 1).collect();
            if !ids.is_empty() {
                return ids;
            }
        }
    }
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_cpu(sysinfo::CpuRefreshKind::nothing()),
    );
    (0..system.cpus().len().clamp(1, MOST_CPUS)).collect()
}

/// A tenth of a GiB, the grain the defaults are given in, and never below one: a guard at 0 could never trip.
fn tenths(gib: f64) -> f64 {
    ((gib * 10.0).round() / 10.0).max(0.1)
}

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
    /// Times of day with limits of their own, each laid over the limits above while it lasts.
    pub schedule: Vec<Window>,
    /// The profile [`Config::with_profile`] chose: laid over the window of the time, so it wins where both speak.
    #[serde(skip)]
    pub chosen: Option<String>,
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
    pub cores: Option<Cores>,
    pub nice: Option<i32>,
}

impl Profile {
    /// What it sets, as `status` shows it.
    pub fn summary(&self) -> String {
        let parts = self.parts();
        if parts.is_empty() { "the machine's own limits".into() } else { parts.join(", ") }
    }

    fn parts(&self) -> Vec<String> {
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
        add("cores", self.cores.as_ref().map(Cores::to_string));
        add("nice", self.nice.map(|v| v.to_string()));
        parts
    }

    fn lay_over(&self, c: &mut Config) {
        let m = &mut c.memory;
        m.start_above_gib = self.start_above_gib.unwrap_or(m.start_above_gib);
        m.stop_below_gib = self.stop_below_gib.unwrap_or(m.stop_below_gib);
        m.kill_below_gib = self.kill_below_gib.unwrap_or(m.kill_below_gib);
        m.run_max_gib = self.run_max_gib.or(m.run_max_gib);
        m.grace_s = self.grace_s.unwrap_or(m.grace_s);
        if let Some(cores) = &self.cores {
            c.cpu.cores = cores.clone();
        }
        c.cpu.nice = self.nice.unwrap_or(c.cpu.nice);
    }
}

/// A time of day with limits of its own, from `from` until `to` in the machine's local time (`HH:MM`; a window may
/// cross midnight). A run takes its slot and CPUs from the window it starts in; the memory guards follow the clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Window {
    pub from: String,
    pub to: String,
    pub heavy_slots: Option<u32>,
    pub start_above_gib: Option<f64>,
    pub stop_below_gib: Option<f64>,
    pub kill_below_gib: Option<f64>,
    pub run_max_gib: Option<f64>,
    pub grace_s: Option<u64>,
    pub cores: Option<Cores>,
    pub nice: Option<i32>,
}

impl Window {
    fn limits(&self) -> Profile {
        Profile {
            start_above_gib: self.start_above_gib,
            stop_below_gib: self.stop_below_gib,
            kill_below_gib: self.kill_below_gib,
            run_max_gib: self.run_max_gib,
            grace_s: self.grace_s,
            cores: self.cores.clone(),
            nice: self.nice,
        }
    }

    /// The minutes of the day it covers, from its start up to (not including) its end.
    fn span(&self) -> Result<(u32, u32)> {
        let (from, to) = (minute_of(&self.from)?, minute_of(&self.to)?);
        if from == to {
            bail!("the window {}-{} covers no time", self.from, self.to);
        }
        Ok((from, to))
    }

    fn covers(&self, minute: u32) -> bool {
        match self.span() {
            Ok((from, to)) if from < to => (from..to).contains(&minute),
            Ok((from, to)) => minute >= from || minute < to,
            Err(_) => false,
        }
    }

    /// What it sets, as `status` shows it.
    pub fn summary(&self) -> String {
        let mut parts = self.heavy_slots.map(|n| vec![format!("heavy slots {n}")]).unwrap_or_default();
        parts.extend(self.limits().parts());
        format!("{}-{}: {}", self.from, self.to, if parts.is_empty() { "nothing".into() } else { parts.join(", ") })
    }
}

/// `HH:MM` (two digits each) as minutes of the day.
fn minute_of(text: &str) -> Result<u32> {
    let b = text.trim().as_bytes();
    let digit = |i: usize| u32::from(b[i] - b'0');
    let parsed = (b.len() == 5 && b[2] == b':' && [0, 1, 3, 4].iter().all(|&i| b[i].is_ascii_digit()))
        .then(|| (digit(0) * 10 + digit(1), digit(3) * 10 + digit(4)))
        .filter(|&(h, m)| h < 24 && m < 60)
        .map(|(h, m)| h * 60 + m);
    parsed.with_context(|| format!("schedule: `{text}` is not a time of day as HH:MM (00:00 to 23:59)"))
}

/// The local time now as the minute of the day and the time zone it was told in, or why it cannot be told (then no
/// window of the schedule applies: a schedule read in the wrong zone would loosen the limits at the wrong hours). It
/// is the wall clock of the machine's own zone (`machine_zone`), the one every run sharing the machine's lock reads,
/// so on the days the clocks change a window may last an hour more or less, and one inside the hour skipped is
/// skipped. `$STAGEHAND_CLOCK_FILE`, a file holding a time as `HH:MM`, stands in for the clock while it holds one, to
/// rehearse the schedule (the lab's own tests set it); nothing else should.
pub fn local_now() -> std::result::Result<(u32, String), String> {
    if let Some(minute) = std::env::var_os("STAGEHAND_CLOCK_FILE")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| minute_of(text.trim()).ok())
    {
        return Ok((minute, "rehearsed".into()));
    }
    let zone = machine_zone()?;
    let name = zone.iana_name().unwrap_or("local").to_string();
    let now = jiff::Timestamp::now().to_zoned_datetime(zone);
    Ok((u32::from(now.hour().unsigned_abs()) * 60 + u32::from(now.minute().unsigned_abs()), name))
}

/// The machine's own time zone, which every run on it shares: on Unix the system's (`/etc/localtime`), never a
/// process's `TZ`, so a run started under `TZ=UTC` counts slots by the same hour as every other run. A file that is
/// there but cannot be read (a link to nothing, say) is an error, so no window applies, rather than a fall back to the
/// run's own `TZ`; only a system with no such file, and Windows, use the zone the platform gives the process.
/// `$STAGEHAND_ZONE_FILE` stands in for the system's file, to rehearse it (the lab's own tests set it); nothing else
/// should.
fn machine_zone() -> std::result::Result<jiff::tz::TimeZone, String> {
    #[cfg(unix)]
    {
        let stand_in = std::env::var_os("STAGEHAND_ZONE_FILE").map(PathBuf::from);
        let path = stand_in.clone().unwrap_or_else(|| PathBuf::from("/etc/localtime"));
        if stand_in.is_some() || std::fs::symlink_metadata(&path).is_ok() {
            let cannot =
                |e: &dyn std::fmt::Display| format!("the machine's time zone ({}) cannot be read: {e}", path.display());
            let data = std::fs::read(&path).map_err(|e| cannot(&e))?;
            // Its name (shown only; the rules are the file's): from the link as written, else the file it resolves
            // to, else the path, where one names a file of the zone database.
            let name = std::fs::read_link(&path)
                .ok()
                .and_then(|link| zone_name(&link))
                .or_else(|| std::fs::canonicalize(&path).ok().and_then(|real| zone_name(&real)))
                .or_else(|| zone_name(&path))
                .unwrap_or_else(|| "localtime".into());
            return jiff::tz::TimeZone::tzif(&name, &data).map_err(|e| cannot(&e));
        }
    }
    jiff::tz::TimeZone::try_system().map_err(|e| format!("the local time zone cannot be read: {e}"))
}

/// The zone database's name of a file under a `zoneinfo` folder (`.../zoneinfo/America/Phoenix`, also under its
/// `posix` and `right` trees), or none.
#[cfg(unix)]
fn zone_name(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    let rest = match text.rfind("/zoneinfo/") {
        Some(i) => &text[i + "/zoneinfo/".len()..],
        None => text.strip_prefix("zoneinfo/")?,
    };
    let rest = rest.strip_prefix("posix/").or_else(|| rest.strip_prefix("right/")).unwrap_or(rest);
    let whole = !rest.is_empty() && rest.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
    whole.then(|| rest.to_string())
}

/// The minute of the day now, where the local time can be told.
pub fn minute_now() -> Option<u32> {
    local_now().ok().map(|(minute, _)| minute)
}

/// The memory guards, in GiB of memory the operating system reports available (Linux's `MemAvailable`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Memory {
    /// A heavy run (a game session, a JVM tool) starts only above this (by default, a quarter of the machine's memory).
    pub start_above_gib: f64,
    /// Below this, everything the lab started is stopped gently (asked to end, then killed after `grace_s`); by
    /// default an eighth of the machine's memory.
    pub stop_below_gib: f64,
    /// Below this, everything the lab started is killed at once (by default a twelfth of the machine's memory).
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
        Memory::for_machine(Machine::current())
    }
}

impl Memory {
    /// The default guards for a machine with this much memory.
    pub fn for_machine(machine: &Machine) -> Memory {
        Memory {
            start_above_gib: tenths(machine.memory_gib * START_SHARE),
            stop_below_gib: tenths(machine.memory_gib * STOP_SHARE),
            kill_below_gib: tenths(machine.memory_gib * KILL_SHARE),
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

/// Which logical CPUs the lab's processes are kept to: a list (`"0,1"`, `"2-3"`), a share of the CPUs stagehand may
/// use (`"all"`, `"half"`, `"quarter"`), or a count (`6`). Shares and counts are taken from the highest-numbered CPUs,
/// away from CPU 0, where interrupts and the user's own programs tend to run (and, on many hybrid processors, from the
/// efficient cores). A share is never fewer than two where there are two, so a game server and its client each have
/// one. A count or a list keeps only the CPUs this process may use, and a list must name one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cores {
    List(String),
    Share(usize),
    Count(usize),
}

impl Cores {
    /// The CPUs it names among `allowed` (the CPUs this process may use, lowest first), lowest first, each once.
    pub fn resolve(&self, allowed: &[usize]) -> Result<Vec<usize>> {
        let n = allowed.len();
        if n == 0 {
            bail!("no CPU may be used");
        }
        let count = match self {
            Cores::List(text) => {
                let named = parse_cores(text)?;
                let mut cores: Vec<usize> = named.iter().copied().filter(|c| allowed.contains(c)).collect();
                if cores.is_empty() {
                    bail!("cpu.cores `{text}` names none of the CPUs this process may use ({})", show_cores(allowed));
                }
                cores.sort_unstable();
                return Ok(cores);
            }
            Cores::Share(0) => bail!("cpu.cores: a share of no CPUs"),
            Cores::Share(of) => (n / of).max(2.min(n)),
            Cores::Count(0) => bail!("cpu.cores asks for no CPUs"),
            // More than there are is all of them, as a list naming CPUs that are not there keeps the ones that are.
            Cores::Count(c) => (*c).min(n),
        };
        Ok(allowed[n - count..].to_vec())
    }

    /// What can be checked without the machine: a list's syntax, a share or count of at least one.
    fn check(&self) -> Result<()> {
        match self {
            Cores::List(text) => parse_cores(text).map(|_| ()),
            Cores::Share(0) | Cores::Count(0) => bail!("cpu.cores names no CPU"),
            _ => Ok(()),
        }
    }
}

impl std::fmt::Display for Cores {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Cores::List(text) => f.write_str(text),
            Cores::Share(1) => f.write_str("all"),
            Cores::Share(2) => f.write_str("half"),
            Cores::Share(4) => f.write_str("quarter"),
            Cores::Share(of) => write!(f, "1/{of}"),
            Cores::Count(n) => write!(f, "{n}"),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum CoresText {
    Count(u64),
    Text(String),
}

impl<'de> Deserialize<'de> for Cores {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(match CoresText::deserialize(d)? {
            CoresText::Count(n) => Cores::Count(usize::try_from(n).map_err(serde::de::Error::custom)?),
            CoresText::Text(text) => match text.trim() {
                "all" => Cores::Share(1),
                "half" => Cores::Share(2),
                "quarter" => Cores::Share(4),
                _ => Cores::List(text),
            },
        })
    }
}

impl Serialize for Cores {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Cores::Count(n) => CoresText::Count(*n as u64).serialize(s),
            other => CoresText::Text(other.to_string()).serialize(s),
        }
    }
}

/// The CPUs the lab's processes are kept to, and at what priority.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cpu {
    /// By default a quarter of the CPUs stagehand may use (never fewer than two where there are two).
    pub cores: Cores,
    /// Unix niceness, 19 being the lowest priority. Windows takes the priority class nearest it: idle from 10, below
    /// normal from 1, normal at 0, above normal below 0.
    pub nice: i32,
}

impl Default for Cpu {
    fn default() -> Self {
        Cpu { cores: Cores::Share(4), nice: 19 }
    }
}

/// The machine-wide lock: how many heavy runs at once, and how long a game session may idle while others wait. (Other
/// tools share the machine by running under `stagehand hold`, not by lock files of their own.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Locks {
    pub heavy_slots: u32,
    /// A game session that has had no request for this many seconds while another project's run waits in line is
    /// stopped gently, giving up its slot; 0 never stops one.
    pub idle_s: u64,
}

impl Default for Locks {
    fn default() -> Self {
        Locks { heavy_slots: 1, idle_s: 30 * 60 }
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

    /// The limits with the profile `name` laid over them (and over the window of the time).
    pub fn with_profile(&self, name: &str) -> Result<Config> {
        if !self.profiles.contains_key(name) {
            let known: Vec<&str> = self.profiles.keys().map(String::as_str).collect();
            bail!(
                "no profile `{name}` in the machine's configuration (it has {})",
                if known.is_empty() { "none".to_string() } else { known.join(", ") }
            );
        }
        Ok(Config { chosen: Some(name.to_string()), ..self.clone() })
    }

    /// The first minute of the day `window` covers.
    pub fn window_minute(&self, window: &Window) -> Option<u32> {
        window.span().ok().map(|(from, _)| from)
    }

    /// The window of the schedule `minute` of the day falls in, if any.
    pub fn window_at(&self, minute: u32) -> Option<&Window> {
        self.schedule.iter().find(|w| w.covers(minute))
    }

    /// The limits in force at `minute` of the day: the machine's, then the window's, then the chosen profile's.
    pub fn at(&self, minute: u32) -> Config {
        self.layered(self.window_at(minute))
    }

    fn layered(&self, window: Option<&Window>) -> Config {
        let mut c = self.clone();
        if let Some(w) = window {
            w.limits().lay_over(&mut c);
            c.locks.heavy_slots = w.heavy_slots.unwrap_or(c.locks.heavy_slots);
        }
        if let Some(p) = self.chosen.as_ref().and_then(|name| self.profiles.get(name)) {
            p.lay_over(&mut c);
        }
        c
    }

    /// The limits in force now (the machine's own where the local time cannot be told).
    pub fn now(&self) -> Config {
        self.at_minute(minute_now())
    }

    /// The limits in force at `minute` of the day, or the machine's own with no minute.
    pub fn at_minute(&self, minute: Option<u32>) -> Config {
        match minute {
            Some(minute) => self.at(minute),
            None => self.layered(None),
        }
    }

    /// The CPUs these limits name on this machine.
    pub fn cores(&self) -> Result<Vec<usize>> {
        self.cpu.cores.resolve(&Machine::current().cpus)
    }

    /// Check the limits that can be in force: the machine's (in force wherever no window is, and whenever the local
    /// time cannot be told, so even under windows that cover the whole day), every window laid over them, and every
    /// profile over each of those.
    pub fn validate(&self) -> Result<()> {
        let base = Config { chosen: None, ..self.clone() };
        let mut covered = vec![None::<usize>; 24 * 60];
        for (i, w) in self.schedule.iter().enumerate() {
            let (from, to) = w.span().with_context(|| format!("schedule window {}", i + 1))?;
            let minutes: Vec<u32> =
                if from < to { (from..to).collect() } else { (from..24 * 60).chain(0..to).collect() };
            for m in minutes {
                if let Some(other) = covered[m as usize].replace(i) {
                    bail!("schedule windows {} and {} overlap at {:02}:{:02}", other + 1, i + 1, m / 60, m % 60);
                }
            }
        }
        base.validate_limits()?;
        for w in &self.schedule {
            base.layered(Some(w)).validate_limits().with_context(|| format!("schedule window {}-{}", w.from, w.to))?;
        }
        for name in self.profiles.keys() {
            let profiled = base.with_profile(name)?;
            profiled.layered(None).validate_limits().with_context(|| format!("profile `{name}`"))?;
            for w in &self.schedule {
                profiled
                    .layered(Some(w))
                    .validate_limits()
                    .with_context(|| format!("profile `{name}` in schedule window {}-{}", w.from, w.to))?;
            }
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
        self.cpu.cores.check()?;
        // Resolved here, so a window's CPUs that cannot be had here say so when the file is read, not after a wait.
        self.cores()?;
        if !(-20..=19).contains(&self.cpu.nice) {
            bail!("cpu.nice must be between -20 and 19");
        }
        if !(1..=MOST_SLOTS).contains(&self.locks.heavy_slots) {
            bail!("locks.heavy_slots must be between 1 and {MOST_SLOTS}");
        }
        Ok(())
    }
}

/// CPUs as a list such as `0-11` or `0,4-5`, the form [`parse_cores`] reads.
pub fn show_cores(cores: &[usize]) -> String {
    let mut sorted = cores.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for c in sorted {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 == c => *end = c,
            _ => runs.push((c, c)),
        }
    }
    let parts: Vec<String> =
        runs.iter().map(|&(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect();
    parts.join(",")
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
        if b >= MOST_CPUS {
            bail!("cpu.cores: `{part}` names CPUs past {}", MOST_CPUS - 1);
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

    #[cfg(unix)]
    #[test]
    fn a_zone_is_named_from_the_zone_databases_own_layouts_only() {
        for (path, name) in [
            ("/usr/share/zoneinfo/America/Phoenix", Some("America/Phoenix")),
            ("../usr/share/zoneinfo/America/Phoenix", Some("America/Phoenix")),
            ("zoneinfo/Etc/UTC", Some("Etc/UTC")),
            ("/usr/share/zoneinfo/posix/Europe/Paris", Some("Europe/Paris")),
            ("/usr/share/zoneinfo/right/America/Havana", Some("America/Havana")),
            ("/etc/zoneinfo/Asia/Tokyo", Some("Asia/Tokyo")),
            ("/var/db/timezone/zoneinfo/Europe/Berlin", Some("Europe/Berlin")),
            ("/etc/custom-zoneinfo/Europe/Berlin", None),
            ("/usr/share/zoneinfo/Etc/../America/Phoenix", None),
            ("/usr/share/zoneinfo/", None),
            ("/etc/localtime", None),
        ] {
            assert_eq!(zone_name(Path::new(path)).as_deref(), name, "{path}");
        }
    }

    #[test]
    fn core_lists_show_as_the_runs_they_hold() {
        assert_eq!(show_cores(&[0, 1, 2, 3]), "0-3");
        assert_eq!(show_cores(&[5, 0, 4, 1]), "0-1,4-5");
        assert_eq!(show_cores(&[3]), "3");
        assert_eq!(parse_cores(&show_cores(&[0, 2, 3, 4, 7])).unwrap(), vec![0, 2, 3, 4, 7]);
    }

    #[test]
    fn core_lists_read_as_written() {
        assert_eq!(parse_cores("0,1").unwrap(), vec![0, 1]);
        assert_eq!(parse_cores("2-3").unwrap(), vec![2, 3]);
        assert_eq!(parse_cores("0, 4-6,4").unwrap(), vec![0, 4, 5, 6]);
        assert!(parse_cores("3-1").is_err());
        assert!(parse_cores("").is_err());
        assert!(parse_cores("a").is_err());
    }

    fn machine(memory_gib: f64, cpus: usize) -> Machine {
        Machine { memory_gib, cpus: (0..cpus).collect() }
    }

    #[test]
    fn the_defaults_come_from_the_machine_not_from_any_one_machine() {
        // 64 GiB: a quarter is 16, an eighth 8, a twelfth 5.3. 8 GiB: 2, 1 and 0.7.
        let big = Memory::for_machine(&machine(64.0, 24));
        assert_eq!((big.start_above_gib, big.stop_below_gib, big.kill_below_gib), (16.0, 8.0, 5.3));
        let small = Memory::for_machine(&machine(8.0, 4));
        assert_eq!((small.start_above_gib, small.stop_below_gib, small.kill_below_gib), (2.0, 1.0, 0.7));
        // 0.375 GiB: an eighth (0.047) and a twelfth (0.031) round to 0, where a guard could never trip: a tenth.
        let tiny = Memory::for_machine(&machine(0.375, 1));
        assert_eq!((tiny.start_above_gib, tiny.stop_below_gib, tiny.kill_below_gib), (0.1, 0.1, 0.1));
    }

    #[test]
    fn cores_are_the_highest_of_those_this_process_may_use() {
        let all: Vec<usize> = (0..24).collect();
        // A quarter of 24 CPUs is 6, the highest six; of 4 it would be 1, and two is the floor; one CPU is one.
        assert_eq!(Cores::Share(4).resolve(&all).unwrap(), (18..24).collect::<Vec<_>>());
        assert_eq!(Cores::Share(4).resolve(&[0, 1, 2, 3]).unwrap(), vec![2, 3]);
        assert_eq!(Cores::Share(4).resolve(&[0]).unwrap(), vec![0]);
        assert_eq!(Cores::Share(2).resolve(&all).unwrap(), (12..24).collect::<Vec<_>>());
        assert_eq!(Cores::Count(3).resolve(&(0..8).collect::<Vec<_>>()).unwrap(), vec![5, 6, 7]);
        assert_eq!(Cores::Count(9).resolve(&(0..8).collect::<Vec<_>>()).unwrap(), (0..8).collect::<Vec<_>>());
        assert!(Cores::Count(0).resolve(&(0..8).collect::<Vec<_>>()).is_err());
        assert!(Cores::Share(0).resolve(&all).is_err());
        // Kept to CPUs 2 and 3 (a taskset, a cpuset): a share is of those, and a list keeps only those it names.
        assert_eq!(Cores::Share(1).resolve(&[2, 3]).unwrap(), vec![2, 3]);
        assert_eq!(Cores::List("0-2".into()).resolve(&[2, 3]).unwrap(), vec![2]);
        assert!(Cores::List("0,1".into()).resolve(&[2, 3]).unwrap_err().to_string().contains("names none"));
        // Online CPUs 0, 2, 4 and 6 (the others offline): half is the highest two of them, and a list may name 6.
        assert_eq!(Cores::Share(2).resolve(&[0, 2, 4, 6]).unwrap(), vec![4, 6]);
        assert_eq!(Cores::List("4,6".into()).resolve(&[0, 2, 4, 6]).unwrap(), vec![4, 6]);
        // A typo cannot make stagehand walk a billion CPUs.
        assert!(parse_cores("0-1000000000").unwrap_err().to_string().contains("past 4095"));
    }

    #[test]
    fn cores_read_as_a_list_a_share_or_a_count() {
        let read = |text: &str| toml::from_str::<Cpu>(&format!("cores = {text}")).unwrap().cores;
        assert_eq!(read("\"0,1\""), Cores::List("0,1".into()));
        assert_eq!(read("\"half\""), Cores::Share(2));
        assert_eq!(read("\"all\""), Cores::Share(1));
        assert_eq!(read("6"), Cores::Count(6));
        assert_eq!(Cores::Share(2).to_string(), "half");
    }

    /// A machine file read with fixed thresholds and CPUs unless it sets its own, so the checks below do not
    /// depend on the machine the tests run on.
    fn machine_file(text: &str) -> Config {
        let base = if text.contains("[memory]") {
            ""
        } else {
            "[memory]\nstart_above_gib = 14\nstop_below_gib = 8\nkill_below_gib = 5\n"
        };
        let cpu = if text.contains("[cpu]") { "" } else { "[cpu]\ncores = \"0\"\n" };
        toml::from_str(&format!("{base}{cpu}{text}")).unwrap()
    }

    #[test]
    fn a_window_lays_its_limits_over_the_machines_while_it_lasts() {
        let c = machine_file(
            "[[schedule]]\nfrom = \"01:00\"\nto = \"09:00\"\nheavy_slots = 2\ncores = \"half\"\nstop_below_gib = 4\nkill_below_gib = 3\n",
        );
        c.validate().unwrap();
        let night = c.at(3 * 60);
        assert_eq!((night.locks.heavy_slots, night.cpu.cores.clone()), (2, Cores::Share(2)));
        assert_eq!(
            (night.memory.stop_below_gib, night.memory.kill_below_gib, night.memory.start_above_gib),
            (4.0, 3.0, 14.0)
        );
        // 09:00 is the first minute after it, 00:59 the last before it.
        for minute in [9 * 60, 59] {
            let day = c.at(minute);
            assert_eq!((day.locks.heavy_slots, day.memory.stop_below_gib), (1, 8.0), "at minute {minute}");
        }
        assert_eq!(c.at(60).locks.heavy_slots, 2);
        assert_eq!(c.at(9 * 60 - 1).locks.heavy_slots, 2);
    }

    #[test]
    fn a_window_may_cross_midnight_and_windows_may_not_overlap() {
        let c = machine_file("[[schedule]]\nfrom = \"22:30\"\nto = \"02:00\"\nheavy_slots = 3\n");
        c.validate().unwrap();
        for (minute, slots) in [(22 * 60 + 29, 1), (22 * 60 + 30, 3), (0, 3), (60 + 59, 3), (2 * 60, 1)] {
            assert_eq!(c.at(minute).locks.heavy_slots, slots, "at minute {minute}");
        }
        let both = machine_file(
            "[[schedule]]\nfrom = \"22:00\"\nto = \"02:00\"\n[[schedule]]\nfrom = \"01:00\"\nto = \"03:00\"\n",
        );
        assert!(both.validate().unwrap_err().to_string().contains("windows 1 and 2 overlap at 01:00"));
        for bad in ["\"24:00\"", "\"01:60\"", "\"noon\"", "\"1:00\"", "\"+1:00\"", "\"4294967295:00\""] {
            let c: Config = toml::from_str(&format!("[[schedule]]\nfrom = {bad}\nto = \"02:00\"\n")).unwrap();
            assert!(format!("{:#}", c.validate().unwrap_err()).contains("HH:MM"), "{bad}");
        }
        let empty = machine_file("[[schedule]]\nfrom = \"02:00\"\nto = \"02:00\"\n");
        assert!(format!("{:#}", empty.validate().unwrap_err()).contains("covers no time"));
    }

    #[test]
    fn a_window_and_a_profile_must_each_keep_the_thresholds_in_order() {
        // The night lowers the stop to 4 but leaves the kill at 5: the guards would kill before they stop.
        let c = machine_file("[[schedule]]\nfrom = \"01:00\"\nto = \"09:00\"\nstop_below_gib = 4\n");
        assert!(format!("{:#}", c.validate().unwrap_err()).contains("window 01:00-09:00"));
        let bad: Config =
            toml::from_str("[memory]\nstart_above_gib = 14\nstop_below_gib = 15\nkill_below_gib = 5\n").unwrap();
        assert!(bad.validate().is_err(), "stop below 15 is above the start at 14");
        assert!(toml::from_str::<Config>("[memory]\nstart_above = 20\n").is_err(), "unknown keys are refused");
        let slots: Config =
            toml::from_str("[[schedule]]\nfrom = \"01:00\"\nto = \"02:00\"\nheavy_slots = 4294967295\n").unwrap();
        assert!(format!("{:#}", slots.validate().unwrap_err()).contains("between 1 and 64"));
    }

    #[test]
    fn a_profile_lays_its_own_limits_over_the_window_of_the_time() {
        let c = machine_file(
            "[memory]\nstart_above_gib = 14\nstop_below_gib = 8\nkill_below_gib = 5\ngrace_s = 5\n\
             [profiles.soak]\nstart_above_gib = 6\nstop_below_gib = 3\nkill_below_gib = 3\ncores = 1\n\
             [[schedule]]\nfrom = \"01:00\"\nto = \"09:00\"\nheavy_slots = 2\nstop_below_gib = 4\nkill_below_gib = 4\nnice = 10\n",
        );
        c.validate().unwrap();
        let soak = c.with_profile("soak").unwrap();
        let day = soak.at(12 * 60);
        assert_eq!((day.memory.start_above_gib, day.memory.stop_below_gib, day.memory.kill_below_gib), (6.0, 3.0, 3.0));
        assert_eq!((day.memory.grace_s, day.cpu.cores.clone(), day.cpu.nice), (5, Cores::Count(1), 19));
        // At night the profile's floors still win, and what it leaves out (the slots, the priority) is the window's.
        let night = soak.at(2 * 60);
        assert_eq!((night.memory.stop_below_gib, night.locks.heavy_slots, night.cpu.nice), (3.0, 2, 10));
        assert!(c.with_profile("other").unwrap_err().to_string().contains("it has soak"));
        let bad: Config = toml::from_str("[memory]\nstart_above_gib = 14\nstop_below_gib = 8\nkill_below_gib = 5\n[profiles.bad]\nstop_below_gib = 20\n").unwrap();
        assert!(format!("{:#}", bad.validate().unwrap_err()).contains("profile `bad`"));
    }
}
