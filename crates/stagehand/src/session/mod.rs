//! A disposable lab session: the game's own dedicated server and any number of clients over loopback, or one
//! single-player game with no server at all, each client in a cache of its own (on a private display, or on none
//! through the lab's agent), with the lab's fixture mod loaded beside the mods under test.
//!
//! The fixture reads one command at a time from `Lua/stagehand-cmd.txt` in each side's cache and answers on that
//! side's console. A tail thread per console keeps the whole console (the game starts it anew every few megabytes),
//! turns every `[STAGEHAND]` line into an event of `events.jsonl`, and hands acknowledgements back to the sender. One
//! process owns a session: other stagehand processes reach it through request files in `<evidence>/control`.

pub mod agent;
mod clock_pilot;
mod console;
mod console_confirm;
pub mod events;
mod evidence;
mod mod_inputs;
#[cfg(target_os = "linux")]
mod renderer;
#[cfg(target_os = "linux")]
mod resources;
mod roster;
#[cfg(target_os = "linux")]
mod screenshot;
pub use agent::Tick;
pub use evidence::Evidence;
pub use mod_inputs::FreshModInputs;
pub use roster::{Client, Roster};

use crate::game::{self, Game};
use crate::machine::{self, Config, Held, Limits, NotRun, Wait, guard, memory};
use anyhow::{Context, Result, bail};
use console_confirm::ConsoleConfirmation;
use events::{EventLog, Said, fields};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The lab's own fixture mod, carried in the binary so an installed `stagehand` needs no checkout.
const FIXTURE: &[(&str, &str)] = &[
    ("mod.info", include_str!("../../../../fixtures/StagehandLab/mod.info")),
    ("42/mod.info", include_str!("../../../../fixtures/StagehandLab/42/mod.info")),
    ("common/mod.info", include_str!("../../../../fixtures/StagehandLab/common/mod.info")),
    (
        "common/media/lua/shared/Stagehand.lua",
        include_str!("../../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua"),
    ),
    (
        "common/media/lua/client/StagehandClient.lua",
        include_str!("../../../../fixtures/StagehandLab/common/media/lua/client/StagehandClient.lua"),
    ),
    (
        "common/media/lua/server/StagehandServer.lua",
        include_str!("../../../../fixtures/StagehandLab/common/media/lua/server/StagehandServer.lua"),
    ),
];
pub const FIXTURE_ID: &str = "StagehandLab";

/// A world with no natural population (a scenario places every zombie it wants), starting at 9 AM, no starter kit.
pub const QUIET_SANDBOX: &str = "SandboxVars = { VERSION = 6, Zombies = 4, StartTime = 2, StarterKit = false,\n\
  ZombieConfig = { PopulationMultiplier = 0.0, PopulationStartMultiplier = 0.0,\n\
    PopulationPeakMultiplier = 0.0, RespawnHours = 0.0, RedistributeHours = 0.0 } }\n";

/// The client's options at the cheap end of every range the game's own code gives them (only how the world looks).
const LOW_GRAPHICS: &str = "bloodDecals=0\nmaxTextureSize=1\nmaxVehicleTextureSize=1\n3DGroundItem=false\ncorpseShadows=false\n\
    perfSkybox=2\nperfPuddles=3\nbPerfReflections=false\nfogQuality=1\npuddles=2\nwater=2\nuiRenderFPS=10\n\
    doVideoEffects=false\ndoWindSpriteEffects=false\ndoDoorSpriteEffects=false\nsimpleWeaponTextures=true\nhighResPlacedItems=false\n";

/// The session's configuration was refused (e.g. duplicate mod IDs, or a role the server will not take): the
/// configuration's fault, not the machine's, so a start is not tried again.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// The lab's owner was interrupted (Ctrl-C or a terminate signal), not a game or machine failure.
#[derive(Debug)]
pub struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("interrupted")
    }
}

impl std::error::Error for Interrupted {}

impl Interrupted {
    pub(crate) fn check() -> Result<()> {
        if guard::interrupted() { Err(Self.into()) } else { Ok(()) }
    }
}

/// The mailbox write succeeded, but this command's matching acknowledgement did not arrive in time.
#[derive(Debug)]
struct UnansweredCommand(String);

impl std::fmt::Display for UnansweredCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UnansweredCommand {}

/// What a session is made of.
#[derive(Debug, Clone)]
pub struct Spec {
    /// Requested mod roots (each a folder with `42/mod.info`), staged with the lab fixture for each game process.
    pub mods: Vec<PathBuf>,
    /// Number of headless clients. With an empty roster the first joins as admin.
    pub clients: u32,
    pub roster: Roster,
    /// Server settings laid over the lab's (`Map`, `PVP`, `SafetySystem`, ...).
    pub server_ini: Vec<(String, String)>,
    /// The world's sandbox settings, as the game's `SandboxVars` file; a quiet world by default.
    pub sandbox: String,
    /// The world's generation seed, so that what world generation places is the same in every session.
    pub seed: String,
    /// The clients' window, in pixels (it may be smaller than the game's options allow).
    pub window: (u32, u32),
    /// Draw the clients with Mesa's software renderer on the lab's own cores, off the graphics card.
    pub software_gl: bool,
    /// Start the clients with the game's `-debug` flag (debug-only options then take effect).
    pub debug: bool,
    pub server_heap_mb: u32,
    pub client_heap_mb: u32,
    /// One single-player game and no server: its one client is the world, and its player starts at `start`.
    pub single_player: bool,
    /// Where a single-player world's player starts.
    pub start: Start,
    /// Start the clients with no display at all: GLFW's null platform and software OpenGL (OSMesa), through the lab's
    /// agent, with no X server and no input tool.
    pub no_display: bool,
    /// Require an externally witnessed, pinned, no-load renderer handoff for this headless solo.
    pub osmesa_witness: Option<String>,
    /// Allow snapshots only of each client’s own private Xvfb framebuffer.
    pub screenshots: bool,
    /// How the game's frames take their step of game time. A fixed tick needs a single-player session: in
    /// multiplayer the server owns the clock.
    pub tick: Tick,
    /// Keep waiting at a fixed frame boundary when an active worker exceeds the warning interval.
    pub require_lockstep: bool,
    /// Permit only the pinned stock single-player world-clock pilot.
    pub clock_pilot: bool,
    /// Load the lab's observation bridge only on an empty server.
    pub director: bool,
    /// The seed of the game's chance in a game the lab's agent runs (`dice_seed`): none, made from `seed`.
    pub dice: Option<u64>,
}

/// A single-player world's map and the square its player starts on.
#[derive(Debug, Clone, PartialEq)]
pub struct Start {
    pub map: String,
    pub x: i64,
    pub y: i64,
    pub z: i64,
}

impl Default for Start {
    /// The game's own Turbo Save Test debug scenario's start: open ground beside a road in the vanilla map.
    fn default() -> Self {
        Start { map: "Muldraugh, KY".into(), x: 11699, y: 6901, z: 0 }
    }
}

impl Start {
    /// `X,Y,Z` on the vanilla map, or `MAP:X,Y,Z`.
    pub fn parse(text: &str) -> Result<Start> {
        let (map, square) = match text.rsplit_once(':') {
            Some((map, square)) => (map.trim().to_string(), square),
            None => (Start::default().map, text),
        };
        let numbers: Vec<i64> = square
            .split(',')
            .map(|n| n.trim().parse())
            .collect::<Result<_, _>>()
            .map_err(|_| anyhow::anyhow!("a start is X,Y,Z (or MAP:X,Y,Z) in whole squares, not {text:?}"))?;
        match numbers[..] {
            [x, y, z] if x >= 0 && y >= 0 && (-32..=31).contains(&z) && !map.is_empty() && !map.contains('\n') => {
                Ok(Start { map, x, y, z })
            }
            _ => bail!("a start is X,Y,Z (or MAP:X,Y,Z) in whole squares, not {text:?}"),
        }
    }
}

impl Default for Spec {
    fn default() -> Self {
        Spec {
            mods: Vec::new(),
            clients: 1,
            roster: Roster::default(),
            server_ini: Vec::new(),
            sandbox: QUIET_SANDBOX.into(),
            seed: "stagehand".into(),
            window: (800, 600),
            software_gl: false,
            debug: false,
            server_heap_mb: 3072,
            client_heap_mb: 4096,
            single_player: false,
            start: Start::default(),
            no_display: false,
            osmesa_witness: None,
            screenshots: false,
            tick: Tick::Wall,
            require_lockstep: false,
            clock_pilot: false,
            director: false,
            dice: None,
        }
    }
}

impl Spec {
    /// Fixed-frame Lua timestamps cannot measure work done inside a single frame.
    pub fn clock_warning(&self) -> Option<&'static str> {
        (self.tick != Tick::Wall).then_some(
            "Fixed ticks freeze Lua getTimestamp, getTimestampMs and getTimeInMillis within each frame. \
             Mods that check elapsed time may skip yields. Use --tick wall to test their deadlines.",
        )
    }

    /// The seed of the game's chance where the lab's agent runs: `dice`, else made from the world's seed (FNV-1a, so
    /// the same seed gives the same dice on every machine).
    pub fn dice_seed(&self) -> u64 {
        self.dice.unwrap_or_else(|| {
            self.seed
                .bytes()
                .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
        })
    }

    /// Refuse what cannot be played: a single-player game has one player and no accounts, and a fixed tick needs a
    /// single-player game (in multiplayer the server owns the clock, and clients follow it).
    pub fn check(&self) -> Result<()> {
        self.roster.validate(self.clients)?;
        if self.require_lockstep && (!self.single_player || self.tick == Tick::Wall) {
            bail!("--require-lockstep needs --single-player and a fixed --tick (1, max, or a numeric rate)");
        }
        if self.director && (self.clients != 0 || self.single_player) {
            bail!("--director requires a dedicated server with --clients 0");
        }
        if let Some(sha) = &self.osmesa_witness
            && !(self.single_player
                && self.no_display
                && self.clients == 1
                && self.tick == Tick::Wall
                && !self.clock_pilot
                && !self.debug
                && self.mods.is_empty()
                && sha.len() == 64
                && sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            bail!(
                "--osmesa-witness needs a lowercase SHA-256 and --single-player --no-display with one stock client at --tick wall"
            );
        }
        if self.clock_pilot
            && !(self.single_player
                && self.no_display
                && self.clients == 1
                && matches!(self.tick, Tick::Fixed { rate } if rate == 1.0)
                && self.mods.is_empty()
                && !self.debug)
        {
            bail!("--clock-pilot needs --single-player --no-display --tick 1 with one client, no mods, and no --debug");
        }
        if self.screenshots && !self.has_client_display() {
            bail!("--screenshots needs a client on a private X display, not --no-display or --clients 0");
        }
        #[cfg(target_os = "linux")]
        if self.screenshots {
            screenshot::check_window(self.window)?;
        }
        if self.single_player {
            if self.clients != 1 {
                bail!("a single-player session has one player, not {} clients", self.clients);
            }
            if !self.roster.clients.is_empty() {
                bail!("a single-player session has no accounts: leave the roster out");
            }
        }
        if !self.single_player && self.server_heap_mb == 0 {
            bail!("--server-heap must be greater than zero for an active server");
        }
        if self.clients > 0 && self.client_heap_mb == 0 {
            bail!("--client-heap must be greater than zero when clients are enabled");
        }
        if self.single_player
            && !regex::Regex::new(r"(?m)^\s*SandboxVars\s*=\s*\{").expect("pattern").is_match(&self.sandbox)
        {
            bail!("a single-player session's sandbox file sets `SandboxVars = {{ ... }}`, as the game's own does");
        }
        if self.tick != Tick::Wall && !self.single_player {
            bail!(
                "a fixed tick ({}) needs a single-player session: in multiplayer the server owns the clock and clients follow it",
                self.tick
            );
        }
        if self.dice.is_some() && !self.uses_agent() {
            bail!(
                "dice need the lab's agent in the game: a single-player session, --no-display with a client, or a fixed tick"
            );
        }
        Ok(())
    }

    /// Whether this session is configured to create private X displays for its clients.
    fn has_client_display(&self) -> bool {
        self.clients > 0 && !self.no_display
    }

    /// Whether a client starts with the lab's agent. A dedicated server has none.
    fn uses_agent(&self) -> bool {
        self.clients > 0 && (self.no_display || self.tick != Tick::Wall || self.single_player)
    }
}

/// Which side a command goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Server,
    Client(u32),
}

impl Side {
    pub fn source(self) -> String {
        match self {
            Side::Server => "server".into(),
            Side::Client(n) => format!("client{n}"),
        }
    }

    pub fn parse(text: &str) -> Option<Side> {
        if text == "server" {
            return Some(Side::Server);
        }
        if text == "client" {
            return Some(Side::Client(0));
        }
        text.strip_prefix("client").and_then(|n| n.parse().ok()).map(Side::Client)
    }

    pub(crate) fn check_clients(self, clients: u32) -> Result<()> {
        if let Side::Client(n) = self
            && n >= clients
        {
            bail!("there is no client{n} (the session has {clients})");
        }
        Ok(())
    }
}

/// A side's answer to a command.
#[derive(Debug, Clone, PartialEq)]
pub struct Ack {
    pub seq: u64,
    pub ok: bool,
    pub verb: String,
    pub result: String,
    pub round_trip: Duration,
}

// The speed command measures neither elapsed world time nor the simulation step.
fn clock_reports_speed(ack: &Ack, multiplier: u64) -> bool {
    let mut fields = ack.result.split_whitespace().filter_map(|w| w.strip_prefix("true="));
    let Some(actual) = fields.next().and_then(|word| word.parse::<f64>().ok()) else { return false };
    let asked = multiplier as f64;
    ack.ok && ack.verb == "clock" && fields.next().is_none() && actual >= asked / 2.0 && actual <= asked * 2.0
}

// A successful clock query is not a successful speed command.
fn finish_speed(mut ack: Ack, reached: bool) -> Ack {
    if !reached {
        ack.ok = false;
        ack.result = format!("server did not confirm the requested speed; last clock: {}", ack.result);
    }
    ack
}

/// A client's first ready observation from its own fixture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClientReady {
    pub client: u32,
    /// Wall time from the lab starting to wait on this client until seeing READY.
    pub after_ms: u64,
    /// The average FPS the fixture read at READY, if the game provided a valid value.
    pub fps: Option<f64>,
}

#[derive(Clone)]
struct ReceivedAck {
    ok: bool,
    verb: String,
    result: String,
}

/// Only the current mailbox command needs an in-memory reply. The archive keeps the other observations.
struct ActiveAck {
    source: String,
    seq: u64,
    verb: String,
    started: Instant,
    deadline: Instant,
    first: Option<ReceivedAck>,
}

#[derive(Default)]
struct Shared {
    active_ack: Option<ActiveAck>,
    /// A key marks READY, even if the fixture could not report FPS.
    ready: HashMap<String, Option<f64>>,
    flags: HashSet<(String, &'static str)>,
    /// A side's own fatal error while loading (its console's line), which no amount of waiting mends.
    fatal: HashMap<String, String>,
    stopped: Option<String>,
}

impl Shared {
    fn record_ack(&mut self, source: &str, seq: u64, ack: ReceivedAck, observed: Instant) -> bool {
        if let Some(active) = &mut self.active_ack
            && active.first.is_none()
            && active.source == source
            && active.seq == seq
            && active.verb == ack.verb
            && (active.started..=active.deadline).contains(&observed)
        {
            active.first = Some(ack);
            return true;
        }
        false
    }
}

fn note_ack(source: &str, seq: u64, ack: ReceivedAck, observed: Instant, rescued: bool, log: &EventLog, state: &State) {
    let mut fields = json!({ "seq": seq, "ok": ack.ok, "verb": ack.verb, "result": ack.result });
    if rescued {
        fields["rescued"] = json!(true);
    }
    // Record both input streams, including late and unrelated rows. A rescued copy is not another reply.
    log.emit(source, "ack", fields);
    if state.0.lock().is_ok_and(|mut s| s.record_ack(source, seq, ack, observed)) {
        state.1.notify_all();
    }
}

/// The game's own words for a load it has given up on: once one is in a side's console, it will not come up.
/// The fatal lines that are the configuration's or the game's code's doing, not the machine's: a run that says one is
/// failed at once and not tried again.
const CLOCK_RESTORE_FAILED: &str = "[STAGEHAND] CLOCK-PILOT-RESTORE-FAILED";
const REFUSALS: &[&str] = &["STAGEHAND agent refused", "[STAGEHAND] SOLO-FAILED", CLOCK_RESTORE_FAILED];

/// A side's fatal line as the error it is: the configuration's (`Refused`) or the machine's, maybe passing.
fn fatal_error(what: &str, line: &str) -> anyhow::Error {
    if REFUSALS.iter().any(|r| line.contains(r)) {
        Refused(format!("{what}: {}", line.trim())).into()
    } else {
        anyhow::anyhow!("{what}: {}", line.trim())
    }
}

const FATAL: &[&str] = &[
    "GameLoadingState$1.run> Exception thrown",
    "Timed out waiting for the server",
    // The lab's agent found the game's code not as it expects: the fixed tick is off, so nothing it would measure holds.
    "STAGEHAND agent refused",
    // The fixture could not start a single-player world.
    "[STAGEHAND] SOLO-FAILED",
    CLOCK_RESTORE_FAILED,
];

type State = Arc<(Mutex<Shared>, Condvar)>;
/// The process groups a session started: each leader's number and the time the kernel started it.
type Groups = Arc<Mutex<Vec<(u32, Option<u64>)>>>;

fn free_port() -> Result<u16> {
    Ok(std::net::UdpSocket::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn token() -> Result<String> {
    let mut bytes = [0u8; 12];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The terms-of-service acceptance the user recorded in their own game; the lab never accepts terms itself.
fn accepted_terms() -> Result<String> {
    let home = std::env::var_os("HOME").context("HOME")?;
    let options = std::fs::read_to_string(PathBuf::from(home).join("Zomboid/options.ini"))
        .context("read ~/Zomboid/options.ini (launch the game once yourself first)")?;
    options
        .lines()
        .find(|l| l.starts_with("termsOfServiceVersion="))
        .map(|l| format!("{l}\n"))
        .context("accept the game's terms of service in your own game before using the lab")
}

/// Every regular file under `root`, sorted, refusing links and special files (a cache holds real bytes).
fn files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
            let path = entry?.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                bail!("symbolic link in a mod: {}", path.display());
            }
            if meta.is_dir() {
                stack.push(path);
            } else {
                crate::game::require_regular_mod_leaf(&path, meta.file_type())?;
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    for path in files(from)? {
        let target = to.join(path.strip_prefix(from)?);
        std::fs::create_dir_all(target.parent().expect("a file has a folder"))?;
        std::fs::copy(&path, &target).with_context(|| format!("copy {}", path.display()))?;
    }
    Ok(())
}

fn literal_mod_cache_component(id: &str) -> bool {
    let mut components = Path::new(id).components();
    !id.contains('\0')
        // components() normalizes some spellings: require the native component to match the actual ID byte-for-byte.
        && matches!(components.next(), Some(std::path::Component::Normal(name)) if name == std::ffi::OsStr::new(id))
        && components.next().is_none()
}

/// Resolve the whole selection before writing a cache or starting any program. Two roots with the same ID would
/// otherwise be copied over one another, leaving a tree that belongs to neither version.
fn plan_mods(roots: &[PathBuf]) -> Result<Vec<(String, &Path)>> {
    let mut planned = Vec::with_capacity(roots.len());
    let mut seen = HashMap::new();
    for root in roots {
        let id = game::mod_id(root)?;
        if !literal_mod_cache_component(&id) {
            return Err(Refused(format!("--mod ID {id:?} must be one literal directory name")).into());
        }
        if id == FIXTURE_ID {
            return Err(Refused(format!("--mod ID {id:?} belongs to the lab's fixture")).into());
        }
        if let Some(first) = seen.insert(id.clone(), root) {
            return Err(Refused(format!(
                "duplicate --mod Build 42 ID {id:?} in {} and {}; pass one folder per ID",
                first.display(),
                root.display()
            ))
            .into());
        }
        planned.push((id, root.as_path()));
    }
    Ok(planned)
}

/// The fixture and the planned mods, installed into a cache's `mods` folder; their IDs, the fixture's first.
fn install_mods(mods_dir: &Path, planned: &[(String, &Path)]) -> Result<Vec<String>> {
    let fixture = mods_dir.join(FIXTURE_ID);
    for (path, text) in FIXTURE {
        let target = fixture.join(path);
        std::fs::create_dir_all(target.parent().expect("a file has a folder"))?;
        std::fs::write(&target, text)?;
    }
    let mut ids = vec![FIXTURE_ID.to_string()];
    for (id, root) in planned {
        let installed = mods_dir.join(id);
        copy_tree(root, &installed)?;
        if game::mod_id(&installed)? != *id {
            return Err(Refused(format!("--mod ID {id:?} changed while preparing {}", root.display())).into());
        }
        ids.push(id.clone());
    }
    Ok(ids)
}

/// Copy the same staged bytes into each client's private cache, before any game can change the staging cache.
fn copy_client_mods(staged: &Path, evidence: &Path, clients: u32) -> Result<()> {
    for n in 0..clients {
        Interrupted::check()?;
        copy_tree(staged, &evidence.join(format!("client{n}-cache/mods")))
            .with_context(|| format!("copy staged mods for client{n}"))?;
    }
    Ok(())
}

fn install_session_mods(
    evidence: &Path,
    spec: &Spec,
    planned: &[(String, &Path)],
    fresh_mod_inputs: Option<&mut FreshModInputs>,
) -> Result<Vec<String>> {
    let cache = if spec.single_player { "client0-cache" } else { "server-cache" };
    let staged = evidence.join(cache).join("mods");
    let ids = install_mods(&staged, planned)?;
    if let Some(inputs) = fresh_mod_inputs {
        // Hash the private cache, never a separate read of the live source. Pin before any game or client copy.
        inputs.verify(&staged, &ids[1..])?;
    }
    if !spec.single_player {
        copy_client_mods(&staged, evidence, spec.clients)?;
    }
    Ok(ids)
}

fn server_ini(spec: &Spec, port: u16, udp: u16, ids: &[String]) -> String {
    let mut ini: BTreeMap<String, String> = [
        ("DefaultPort", port.to_string()),
        ("UDPPort", udp.to_string()),
        ("Mods", ids.join(";")),
        ("WorkshopItems", String::new()),
        ("DoLuaChecksum", "false".into()),
        ("Public", "false".into()),
        ("UPnP", "false".into()),
        ("Open", "true".into()),
        ("AutoCreateUserInWhiteList", "true".into()),
        ("MaxPlayers", (spec.clients + 2).to_string()),
        ("PVP", "false".into()),
        ("PauseEmpty", "false".into()),
        ("Map", "Muldraugh, KY".into()),
        ("Password", String::new()),
        ("RCONPassword", String::new()),
        ("SleepAllowed", "false".into()),
        ("SpawnPoint", "0,0,0".into()),
        ("BackupsOnStart", "false".into()),
        ("BackupsOnVersionChange", "false".into()),
        ("Seed", spec.seed.clone()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    for (k, v) in &spec.server_ini {
        ini.insert(k.clone(), v.clone());
    }
    ini.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

const AGENT_PIXEL_FALLBACK: &str = "agent-pixel-fallback";
const AGENT_PIXEL_PREFIX: &[u8] = b"STAGEHAND agent kept the pixels of zombie/";
const AGENT_PIXEL_NAME_MAX: usize = 256;
// Capture no more than the class name, the delimiter and the first exception byte from a candidate line.
const AGENT_PIXEL_HEAD: usize = AGENT_PIXEL_PREFIX.len() + AGENT_PIXEL_NAME_MAX + 3;

fn agent_pixel_fallback(line: &[u8]) -> bool {
    let Some(tail) = line[..line.len().min(AGENT_PIXEL_HEAD)].strip_prefix(AGENT_PIXEL_PREFIX) else { return false };
    let Some(end) = tail.iter().position(|&c| c == b':') else { return false };
    end <= AGENT_PIXEL_NAME_MAX
        && tail[end..]
            .strip_prefix(b": ")
            .and_then(|s| s.first())
            .is_some_and(|b| !b.is_ascii_whitespace() && !b.is_ascii_control())
        && tail[..end]
            .split(|&c| c == b'/')
            .all(|part| !part.is_empty() && part.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$'))
}

/// Advisory observation of the fresh, opened no-display child's JVM output file. It is not a proof of which
/// code in that JVM wrote a line and silence does not certify pixel suppression. Never consult an old archive.
struct OwnerPixelOutput {
    file: File,
    offset: u64,
    head: Vec<u8>,
}

impl OwnerPixelOutput {
    fn poll(&mut self) -> std::io::Result<bool> {
        if self.file.metadata()?.len() < self.offset {
            return Err(std::io::Error::other("the owned JVM output was truncated"));
        }
        let mut chunk = [0; 16 * 1024];
        for _ in 0..4 {
            // Do not share a seek cursor with the append-only subprocess handles.
            #[cfg(unix)]
            let count = std::os::unix::fs::FileExt::read_at(&self.file, &mut chunk, self.offset)?;
            #[cfg(windows)]
            let count = std::os::windows::fs::FileExt::seek_read(&self.file, &mut chunk, self.offset)?;
            if count == 0 {
                break;
            }
            self.offset += count as u64;
            for part in chunk[..count].split_inclusive(|&c| c == b'\n') {
                let keep = (AGENT_PIXEL_HEAD - self.head.len()).min(part.len());
                self.head.extend_from_slice(&part[..keep]);
                if part.ends_with(b"\n") {
                    let found = agent_pixel_fallback(&self.head);
                    self.head.clear();
                    if found {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

struct OwnerOutput {
    path: PathBuf,
    pixels: Option<OwnerPixelOutput>,
}

impl OwnerOutput {
    fn client(path: PathBuf, no_display: bool) -> std::io::Result<(Self, File, File)> {
        let out = File::options().read(no_display).append(true).create_new(true).open(&path)?;
        let err = out.try_clone()?;
        let pixels = if no_display {
            out.try_clone().ok().map(|file| OwnerPixelOutput { file, offset: 0, head: Vec::new() })
        } else {
            None
        };
        Ok((Self { path, pixels }, out, err))
    }

    fn note_pixels(&mut self, source: &str, log: &EventLog) {
        match self.pixels.as_mut().map(OwnerPixelOutput::poll) {
            Some(Ok(true)) => {
                self.pixels = None; // Once per owned client, independent of any number of fallback lines.
                log.emit(source, AGENT_PIXEL_FALLBACK, json!({ "observed": true, "plane": "owner-jvm-output" }));
            }
            Some(Err(_)) => self.pixels = None,
            _ => {}
        }
    }
}

/// Keep a side's fatal line (the first it says), if this line is one.
fn note_fatal(source: &str, line: &str, log: &EventLog, state: &State) {
    if agent_pixel_fallback(line.as_bytes()) || !FATAL.iter().any(|f| line.contains(f)) {
        return;
    }
    let fresh = state.0.lock().map(|s| !s.fatal.contains_key(source)).unwrap_or(false);
    if fresh {
        log.emit(source, "fatal", json!({ "line": line, "rescued": true }));
        if let Ok(mut s) = state.0.lock() {
            s.fatal.insert(source.to_string(), line.to_string());
        }
        state.1.notify_all();
    }
}

/// Read the start of a side's own output for fatal lines: the lab's agent speaks there before the game's console
/// file exists, so a refusal it makes as the game starts is not in the console at all.
fn early_fatal(stdout: &Path, source: &str, log: &EventLog, state: &State) {
    const START: u64 = 1 << 20;
    let Ok(file) = File::open(stdout) else { return };
    let mut bytes = Vec::new();
    let _ = file.take(START).read_to_end(&mut bytes);
    for line in String::from_utf8_lossy(&bytes).lines() {
        note_fatal(source, line, log, state);
    }
}

fn rescue(stdout: &Path, source: &str, log: &EventLog, state: &State) {
    let Ok(bytes) = File::open(stdout).and_then(console::rescue_bytes) else { return };
    for raw in console::rescue_lines(&bytes) {
        let decoded = String::from_utf8_lossy(raw);
        let line = decoded.trim_end_matches('\r');
        // An exception may quote the fixture wire; this line is a diagnostic, not a command reply.
        if agent_pixel_fallback(line.as_bytes()) {
            continue;
        }
        let observed = Instant::now();
        // A side's last words (the agent refusing, a world that would not start) are kept as surely as its answers.
        note_fatal(source, line, log, state);
        if let Some(Said::Ack { seq, ok, verb, result }) = events::parse(line) {
            note_ack(source, seq, ReceivedAck { ok, verb, result }, observed, true, log, state);
        }
    }
}

/// Follow a side's console until done; keep the full console, its events and the advisory owner output together.
fn follow(
    console: PathBuf,
    full: PathBuf,
    mut output: OwnerOutput,
    source: String,
    log: Arc<EventLog>,
    state: State,
    done: Arc<AtomicBool>,
) {
    let mut cursor = console::Tail::default();
    let mut lines = console::Lines::default();
    let mut bytes = [0; console::CHUNK_BYTES];
    let mut kept = match File::options().create(true).append(true).open(&full) {
        Ok(file) => Some(file),
        Err(error) => {
            log.note_console_gap(&source, &format!("cannot open raw console archive: {error}"));
            None
        }
    };
    loop {
        let last = done.load(Ordering::SeqCst);
        let more = match cursor.poll(&console, &mut bytes, last) {
            Ok(chunk) => {
                if chunk.restarted {
                    // Even byte zero could be a fragment if rotation cut an in-flight line.
                    lines.uncertain();
                    log.note_console_gap(&source, "console restarted; cannot qualify coverage of the old generation");
                    log.emit("lab", "console-restarted", json!({ "of": source }));
                    rescue(&output.path, &source, &log, &state);
                }
                let bytes = &bytes[..chunk.len];
                // Keep bytes before parsing, including discarded lines and UTF-8 fragments.
                if let Some(file) = kept.as_mut()
                    && let Err(error) = file.write_all(bytes)
                {
                    log.note_console_gap(&source, &format!("raw console archive write failed: {error}"));
                    kept = None;
                }
                lines.push(
                    bytes,
                    |line| read_line(&source, line, &log, &state),
                    || {
                        log.note_console_gap(
                            &source,
                            "oversized console line; raw bytes kept if available, event not decoded",
                        );
                    },
                );
                chunk.more
            }
            Err(error) => {
                log.note_console_gap(&source, &format!("console read failed: {error}"));
                if lines.unfinished() {
                    lines.uncertain();
                }
                false
            }
        };
        output.note_pixels(&source, &log);
        if more {
            // Drain the backlog without keeping it in memory or sleeping after every fixed chunk.
            std::thread::yield_now();
        } else if last {
            if lines.unfinished() {
                log.note_console_gap(&source, "console ended without a complete line");
            }
            return;
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn ready_fps(status: &str) -> Option<f64> {
    fields(status).get("fps").and_then(Value::as_f64).filter(|fps| fps.is_finite() && *fps >= 0.0).map(f64::abs)
}

fn read_line(source: &str, line: &str, log: &EventLog, state: &State) {
    // The raw diagnostic is handled only on owned JVM output. In particular, its quoted failure text is not fatal.
    if agent_pixel_fallback(line.as_bytes()) {
        return;
    }
    // Do not let diagnostic/archive IO or the state mutex move a pre-dispatch line into the active window.
    let observed = Instant::now();
    let (lock, signal) = &**state;
    let flag = |name: &'static str| {
        if let Ok(mut s) = lock.lock() {
            s.flags.insert((source.to_string(), name));
        }
        signal.notify_all();
    };
    if line.contains("SERVER STARTED") {
        log.emit(source, "server-started", json!({}));
        flag("started");
    }
    if line.contains("exit zombie.gameStates.LoadingQueueState") {
        flag("loaded");
    }
    if FATAL.iter().any(|f| line.contains(f)) {
        log.emit(source, "fatal", json!({ "line": line }));
        if let Ok(mut s) = lock.lock() {
            s.fatal.entry(source.to_string()).or_insert_with(|| line.to_string());
        }
        signal.notify_all();
    }
    if line.contains("Exception") || line.contains("ERROR:") || line.contains("STACK TRACE") {
        log.emit(source, "error", json!({ "line": line }));
    }
    let Some(said) = events::parse(line) else { return };
    match said {
        Said::Event { kind, .. } | Said::Observation { kind, .. } if kind == AGENT_PIXEL_FALLBACK => (),
        Said::Ack { seq, ok, verb, result } => {
            note_ack(source, seq, ReceivedAck { ok, verb, result }, observed, false, log, state);
        }
        Said::Event { kind, text } => {
            let mut f = fields(&text);
            // Ordinary game events cannot be mistaken for a command's typed observation.
            f.remove("command_observation");
            log.emit(source, &kind, Value::Object(f));
        }
        Said::Observation { kind, fields } => log.emit(source, &kind, Value::Object(fields)),
        Said::Ready(status) => {
            let fps = ready_fps(&status);
            log.emit(source, "ready", json!({ "status": status }));
            if let Ok(mut s) = lock.lock() {
                s.ready.entry(source.to_string()).or_insert(fps);
            }
            signal.notify_all();
        }
        Said::Other(text) => log.emit(source, "said", json!({ "text": text })),
    }
}

/// The JVM option giving a game process a temporary folder of its own in its cache (made here). The game unpacks native
/// libraries there each time it starts (SQLite's), and a lab game that is ended never deletes them: in the machine's
/// shared temporary folder they pile up against its space or the user's quota there, and a full one stops the next
/// game loading its saves. In the cache they go with the session's folder.
fn private_tmp(cache: &Path) -> Result<String> {
    let tmp = cache.join("tmp");
    std::fs::create_dir_all(&tmp)?;
    Ok(format!("-Djava.io.tmpdir={}", tmp.display()))
}

/// Keep the game's Java and environment fallback home inside this side's disposable cache.
/// The JDK does not derive user.home from HOME on Linux; keep both paths explicit without
/// altering the controller's home or copying any player data.
fn private_game_home(command: &mut Command, cache: &Path) -> Result<()> {
    let home = cache.join("home");
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&home)
    };
    #[cfg(not(unix))]
    let created = std::fs::create_dir(&home);
    created.with_context(|| format!("create a private home in {}", cache.display()))?;
    let mut property = OsString::from("-Duser.home=");
    property.push(home.as_os_str());
    command.env("HOME", &home).arg(property);
    Ok(())
}

/// The quotes belong to HotSpot's option parser, not a shell. A colon in the filename is not a field separator.
fn gc_log_option(path: &Path) -> Result<OsString> {
    let encoded = path.as_os_str().as_encoded_bytes();
    if let Some(token) = ["\"", "%p", "%t", "%hn"]
        .into_iter()
        .find(|token| encoded.windows(token.len()).any(|part| part == token.as_bytes()))
    {
        return Err(Refused(format!(
            "the evidence path contains {token:?}, which the JVM treats as syntax in a GC log filename: {}",
            path.display()
        ))
        .into());
    }
    let mut option = OsString::from("-Xlog:gc:file=\"");
    option.push(path.as_os_str());
    option.push("\":uptime,time");
    Ok(option)
}

/// Start Xvfb on a free display (`-displayfd`, kept to the lab's CPUs): the child and its display's name.
#[cfg(target_os = "linux")]
fn start_display(
    log: &Path,
    window: (u32, u32),
    limits: &Limits,
    screenshots: bool,
) -> Result<(Child, String, Option<screenshot::Frame>)> {
    use std::io::{BufRead, BufReader};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        bail!("pipe failed");
    }
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let write_fd = write.as_raw_fd();
    let lease = screenshots.then(screenshot::Lease::new).transpose()?;
    let mut command = Command::new("Xvfb");
    let cookie = lease.as_ref().map(|lease| lease.configure_server(&mut command)).transpose()?;
    command
        .args(["-displayfd", &write_fd.to_string(), "-screen", "0", &format!("{}x{}x24", window.0, window.1)])
        .args(["-nolisten", "tcp"])
        .stdin(Stdio::null())
        .stdout(File::create(log)?)
        .stderr(Stdio::from(File::options().append(true).open(log)?));
    guard::confine(&mut command, limits);
    unsafe {
        command.pre_exec(move || {
            // The write end survives exec, for the child only.
            if libc::fcntl(write_fd, libc::F_SETFD, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context("start Xvfb")?;
    drop(write);
    // Read with a time limit: an Xvfb that never says its display must not hold the session (and its slot).
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(File::from(read).take(12)).read_line(&mut line);
        let _ = tx.send(line);
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let line = loop {
        if let Err(error) = Interrupted::check() {
            stop_child(&mut child, Duration::from_secs(2));
            return Err(error);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break String::new();
        }
        match rx.recv_timeout(left.min(Duration::from_millis(100))) {
            Ok(line) => break line,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break String::new(),
        }
    };
    let Some(number) = screenshot::display_number(&line) else {
        stop_child(&mut child, Duration::from_secs(2));
        bail!("Xvfb did not report a numeric display within 30 s");
    };
    let frame = match lease
        .zip(cookie)
        .map(|(lease, cookie)| {
            lease.authorize_client(number, &cookie)?;
            lease.pin(number, child.id(), window)
        })
        .transpose()
    {
        Ok(frame) => frame,
        Err(error) => {
            stop_child(&mut child, Duration::from_secs(2));
            return Err(Refused(format!("Xvfb did not provide its private framebuffer: {error:#}")).into());
        }
    };
    Ok((child, format!(":{number}"), frame))
}

/// The mailbox command was published but its acknowledgement has not been proved.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingAck {
    pub(crate) side: Side,
    pub(crate) seq: u64,
}

/// A running session.
pub struct Session {
    pub dir: PathBuf,
    pub log: Arc<EventLog>,
    pub clients: u32,
    client_readiness: Vec<ClientReady>,
    state: State,
    /// The dedicated server; none in a single-player session.
    server: Option<Child>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    others: Vec<(String, Child)>,
    groups: Groups,
    displays: Vec<String>,
    #[cfg(target_os = "linux")]
    frames: Vec<screenshot::Frame>,
    #[cfg(target_os = "linux")]
    screenshot_output: Option<screenshot::Output>,
    window: (u32, u32),
    seq: u64,
    pending_ack: Option<PendingAck>,
    done: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// How long `serve` may go without a request while another project waits for a slot (`locks.idle_s`).
    idle: Option<Duration>,
    /// The machine's limits, to tell whether every slot is held when the session idles.
    machine: machine::Config,
    _held: Held,
    /// Said once the session gives its slot up for idling: dropped after the slot, so the slot never looks held and
    /// unclaimed at once.
    releasing: Option<machine::lock::Releasing>,
}

/// A terminal condition reported by a session's watchdog or console, including the last drain on shutdown.
#[derive(Debug)]
pub enum ShutdownIssue {
    Stopped(String),
    Failed(String),
}

/// How `serve` ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Served {
    pub why: String,
    /// Stopped by the lab for idling while another project waited for its slot: not a failure.
    pub stopped: bool,
}

#[derive(Debug)]
struct WaitExpired;

impl std::fmt::Display for WaitExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("timed out")
    }
}

impl std::error::Error for WaitExpired {}

fn wait_until<T>(state: &State, timeout: Duration, check: impl FnMut(&Shared) -> Option<T>) -> Result<T> {
    wait_until_at(state, Instant::now() + timeout, check)
}

struct AckWait<'a> {
    state: &'a State,
    started: Instant,
    deadline: Instant,
}

impl<'a> AckWait<'a> {
    fn publish(
        state: &'a State,
        source: String,
        seq: u64,
        verb: &str,
        timeout: Duration,
        publish: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<Self> {
        let mut shared = state.0.lock().map_err(|_| anyhow::anyhow!("session state poisoned"))?;
        anyhow::ensure!(shared.active_ack.is_none(), "already waiting for a mailbox acknowledgement");
        let started = Instant::now();
        let deadline = started.checked_add(timeout).context("mailbox acknowledgement timer would overflow")?;
        // Hold the slot lock through publication. A reply may be parsed as soon as rename makes the mailbox
        // visible, before the sender even starts to wait. A failed rename never opens a slot.
        publish()?;
        shared.active_ack = Some(ActiveAck { source, seq, verb: verb.into(), started, deadline, first: None });
        Ok(Self { state, started, deadline })
    }
}

impl Drop for AckWait<'_> {
    fn drop(&mut self) {
        // Releasing the live slot is not proof of delivery or a decision to reuse this session.
        self.state.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active_ack = None;
    }
}

fn ack_poll_cutoff(now: Instant, deadline: Instant) -> Instant {
    now.checked_add(Duration::from_secs(1)).map_or(deadline, |pulse| pulse.min(deadline))
}

fn wait_until_at<T>(state: &State, deadline: Instant, mut check: impl FnMut(&Shared) -> Option<T>) -> Result<T> {
    let (lock, signal) = &**state;
    let mut shared = lock.lock().map_err(|_| anyhow::anyhow!("session state poisoned"))?;
    loop {
        Interrupted::check()?;
        if let Some(v) = check(&shared) {
            return Ok(v);
        }
        if let Some(reason) = &shared.stopped {
            bail!("the session was stopped: {reason}");
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(WaitExpired.into());
        }
        let (next, _) = signal
            .wait_timeout(shared, (deadline - now).min(Duration::from_millis(250)))
            .map_err(|_| anyhow::anyhow!("poisoned"))?;
        shared = next;
    }
}

impl Session {
    /// Take a heavy slot (as `wait` allows), then start the server and the clients and wait until every client is in
    /// the game. `config` is the machine's configuration (with any profile laid over it).
    pub fn start(
        game: &Game,
        dir: &Path,
        spec: &Spec,
        config: &Config,
        wait: Wait,
        note: impl FnMut(&str),
    ) -> Result<std::result::Result<Session, NotRun>> {
        Self::start_attempt(game, &mut Evidence::new(dir)?, spec, config, wait, note)
    }

    /// Start in this run's evidence directory after any previous attempt has ended and been archived.
    pub fn start_attempt(
        game: &Game,
        evidence: &mut Evidence,
        spec: &Spec,
        config: &Config,
        wait: Wait,
        note: impl FnMut(&str),
    ) -> Result<std::result::Result<Session, NotRun>> {
        Self::start_attempt_with_mod_inputs(game, evidence, spec, config, wait, note, None)
    }

    /// Start in a fresh-round series, retaining the same selected mod input identity across attempts and rounds.
    pub fn start_attempt_with_mod_inputs(
        game: &Game,
        evidence: &mut Evidence,
        spec: &Spec,
        config: &Config,
        wait: Wait,
        note: impl FnMut(&str),
        mut fresh_mod_inputs: Option<&mut FreshModInputs>,
    ) -> Result<std::result::Result<Session, NotRun>> {
        Interrupted::check()?;
        spec.check()?;
        if !cfg!(target_os = "linux") {
            bail!("game sessions need Linux for now");
        }
        evidence.protect_mod_sources(&spec.mods)?;
        let mods = plan_mods(&spec.mods)?;
        if spec.clock_pilot {
            clock_pilot::check_game(&game.jar).map_err(|error| Refused(format!("clock pilot: {error:#}")))?;
        }
        if spec.has_client_display() {
            for tool in ["Xvfb", "xdotool"] {
                if Command::new("sh")
                    .args(["-c", &format!("command -v {tool}")])
                    .stdout(Stdio::null())
                    .status()
                    .map(|s| !s.success())
                    .unwrap_or(true)
                {
                    bail!(
                        "{tool} is needed for game sessions with clients on a display (or start them with no display)"
                    );
                }
            }
        }
        if spec.uses_agent() || spec.director {
            agent::check_runtime(&game.java)?;
        }
        let terms = accepted_terms()?;
        // The session's JVMs take their heaps as they get going: it starts only with room for them above the stop line.
        let server_mb = if spec.single_player { 0.0 } else { f64::from(spec.server_heap_mb) };
        let need_gib = (server_mb + f64::from(spec.clients) * f64::from(spec.client_heap_mb)) / 1024.0;
        let held = match machine::start_session(config, need_gib, wait, note)? {
            Ok(held) => held,
            Err(not_run) => return Ok(Err(not_run)),
        };
        Interrupted::check()?;
        // Admission precedes even the ordinary loader probe. A witnessed run never probes in this process.
        #[cfg(target_os = "linux")]
        let refuse_renderer = |e: anyhow::Error| {
            if e.is::<Interrupted>() { e } else { Refused(format!("no-display renderer: {e:#}")).into() }
        };
        #[cfg(target_os = "linux")]
        let osmesa = if let Some(expected) = spec.osmesa_witness.as_deref() {
            Some(renderer::Image::pinned(expected, &game.dir).map_err(refuse_renderer)?)
        } else if spec.no_display && spec.clients > 0 {
            let path = agent::find_osmesa(&game::libraries(&game::steam_roots())).map_err(|tried| {
                anyhow::anyhow!(
                    "a client with no display needs a software OpenGL library (libOSMesa.so.8) this machine can load: \
                     install your distribution's OSMesa, or let Steam install its Linux Runtime 4, or start the clients \
                     on a display. Tried: {tried}"
                )
            })?;
            Some(renderer::Image::selected(path).map_err(refuse_renderer)?)
        } else {
            None
        };
        Interrupted::check()?;
        let dir = evidence.claim()?.to_owned();
        #[cfg(target_os = "linux")]
        let renderer = osmesa.map(|image| image.bind(&dir)).transpose().map_err(refuse_renderer)?;
        // The filename suffix is fixed; check the canonical evidence path before starting any game process.
        if spec.clients != 0 {
            gc_log_option(&dir)?;
        }
        #[cfg(target_os = "linux")]
        let screenshot_output = spec.screenshots.then(|| screenshot::Output::new(&dir)).transpose()?;
        std::fs::create_dir(dir.join("control"))?;
        let log = Arc::new(EventLog::create(&dir.join("events.jsonl"))?);
        let limits = Limits::admitted(config, &held)?;
        log.emit(
            "lab",
            "session-start",
            json!({ "clients": spec.clients, "mods": spec.mods, "seed": spec.seed, "window": [spec.window.0, spec.window.1],
                    "single_player": spec.single_player, "display": spec.has_client_display(), "tick": spec.tick.to_string(),
                    "director": spec.director, "require_lockstep": spec.require_lockstep,
                    "dice": spec.uses_agent().then(|| spec.dice_seed().to_string()) }),
        );
        if let Some(warning) = spec.clock_warning() {
            log.emit("lab", "clock-limit", json!({ "intra_frame_time": false, "detail": warning }));
        }
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let done = Arc::new(AtomicBool::new(false));
        let groups = Arc::new(Mutex::new(Vec::new()));
        let stdin = Arc::new(Mutex::new(None));
        let agent_jar = if spec.uses_agent() || spec.director {
            let jar = dir.join("stagehand-agent.jar");
            if jar.to_string_lossy().contains('=') {
                bail!("the evidence folder's path may not hold `=` (the JVM reads the agent's options after one)");
            }
            agent::write_jar(&jar)?;
            Some(jar)
        } else {
            None
        };

        // Stage requested mod trees once, then finish every client copy before starting any game.
        let ids = install_session_mods(&dir, spec, &mods, fresh_mod_inputs.as_deref_mut())?;
        if let Some(hash) = fresh_mod_inputs.and_then(|inputs| inputs.sha256()) {
            log.emit("lab", "staged-mod-inputs", json!({ "sha256": hash, "ids": &ids[1..] }));
        }

        // The server, unless the session is one single-player game.
        let mut threads = Vec::new();
        let (mut server, mut port, mut admin, mut password) = (None, 0, String::new(), String::new());
        if !spec.single_player {
            let server_cache = dir.join("server-cache");
            port = free_port()?;
            let mut udp = free_port()?;
            while udp == port {
                udp = free_port()?;
            }
            admin = loop {
                let name = format!("labadmin{}", &token()?[..6]);
                if !spec
                    .roster
                    .clients
                    .iter()
                    .any(|c| c.username.as_ref().is_some_and(|u| u.eq_ignore_ascii_case(&name)))
                {
                    break name;
                }
            };
            password = token()?;
            std::fs::create_dir_all(server_cache.join("Server"))?;
            std::fs::create_dir_all(server_cache.join("Lua"))?;
            std::fs::write(server_cache.join("Server/stagehand.ini"), server_ini(spec, port, udp, &ids))?;
            std::fs::write(server_cache.join("Server/stagehand_SandboxVars.lua"), &spec.sandbox)?;
            let mut java = game::java(game, &limits);
            private_game_home(&mut java, &server_cache)?;
            if spec.director {
                let jar = agent_jar.as_ref().expect("director agent");
                java.arg(format!("-javaagent:{}=clock=wall", jar.display())).arg("-Dstagehand.director=true");
            }
            #[cfg(target_os = "linux")]
            if spec.screenshots {
                screenshot::no_display_env(&mut java, &server_cache.join("display-runtime"))?;
            }
            java.args([
                &format!("-Xms{}m", spec.server_heap_mb.min(512)),
                &format!("-Xmx{}m", spec.server_heap_mb),
                "-Djava.awt.headless=true",
                "-Dzomboid.steam=0",
            ])
            .arg(private_tmp(&server_cache)?)
            .args(["-cp", ".:projectzomboid.jar", "zombie.network.GameServer"])
            .arg(format!("-cachedir={}", server_cache.display()))
            .args(["-nosteam", "-servername", "stagehand", "-ip", "127.0.0.1"])
            .args(["-port", &port.to_string(), "-udpport", &udp.to_string()])
            .args(["-adminusername", &admin, "-adminpassword", &password]);
            let (mut command, enforcement) = guard::prepare(&java, &limits);
            // Both streams append, so each line lands at the end however the two interleave, and a reader that starts
            // at the end (`console_confirm`) sees every line written after it.
            let server_log = dir.join("server.log");
            File::create(&server_log)?;
            let appending = || File::options().append(true).open(&server_log);
            command.stdin(Stdio::piped()).stdout(appending()?).stderr(Stdio::from(appending()?));
            Interrupted::check()?;
            let mut child = command.spawn().context("start the dedicated server")?;
            *stdin.lock().expect("fresh lock") = child.stdin.take();
            groups.lock().expect("fresh lock").push((child.id(), guard::start_time(child.id())));
            log.emit(
                "lab",
                "spawn",
                json!({ "what": "server", "pid": child.id(), "port": port, "enforcement": enforcement.to_string() }),
            );
            server = Some(child);
            threads.push({
                let (log, state, done) = (log.clone(), state.clone(), done.clone());
                let (console, full) = (server_cache.join("server-console.txt"), dir.join("server-full.log"));
                let output = OwnerOutput { path: server_log, pixels: None };
                std::thread::spawn(move || follow(console, full, output, "server".into(), log, state, done))
            });
        }
        let watchdog = {
            let (log, state, done, groups, stdin, limits) =
                (log.clone(), state.clone(), done.clone(), groups.clone(), stdin.clone(), limits.clone());
            std::thread::spawn(move || watch(limits, log, state, done, groups, stdin))
        };
        threads.push(watchdog);
        let mut session = Session {
            dir: dir.clone(),
            log: log.clone(),
            clients: spec.clients,
            client_readiness: Vec::new(),
            state: state.clone(),
            server,
            stdin,
            others: Vec::new(),
            groups,
            displays: Vec::new(),
            #[cfg(target_os = "linux")]
            frames: Vec::new(),
            #[cfg(target_os = "linux")]
            screenshot_output,
            window: spec.window,
            seq: 0,
            pending_ack: None,
            done,
            threads,
            idle: (config.locks.idle_s > 0).then(|| Duration::from_secs(config.locks.idle_s)),
            machine: config.clone(),
            _held: held,
            releasing: None,
        };
        session.record(port)?;
        if session.server.is_some() {
            session.wait_progressing("server", Side::Server).context("the server did not start")?;
        }
        // A roster's accounts are made, and their roles given, before any client starts: a name or role the
        // server refuses is the configuration's fault, said once, before a client has loaded.
        let mut accounts = Vec::new();
        if !spec.roster.clients.is_empty() {
            session.wait_answering().context("the server did not start answering")?;
            for (n, client) in spec.roster.clients.iter().enumerate() {
                let (user, pass) = (client.username(n), token()?);
                session.prepare_account(&user, &pass, &client.role)?;
                accounts.push((user, pass));
            }
        }

        // The clients, each on a display of its own or on none.
        for n in 0..spec.clients {
            Interrupted::check()?;
            let source = format!("client{n}");
            #[cfg(target_os = "linux")]
            if spec.has_client_display() {
                let (display, name, frame) =
                    start_display(&dir.join(format!("display{n}.log")), spec.window, &limits, spec.screenshots)?;
                if let Some(frame) = frame {
                    session.frames.push(frame);
                }
                session.groups.lock().expect("lock").push((display.id(), guard::start_time(display.id())));
                session.log.emit(
                    "lab",
                    "spawn",
                    json!({ "what": format!("display{n}"), "pid": display.id(), "display": name }),
                );
                session.displays.push(name);
                session.others.push((format!("display{n}"), display));
            }
            let cache = dir.join(format!("{source}-cache"));
            std::fs::create_dir_all(cache.join("Lua"))?;
            if spec.clock_pilot {
                std::fs::write(cache.join("Lua/stagehand-clock-pilot.txt"), "enabled\n")?;
            }
            let user = if spec.single_player {
                // The fixture starts this world from the main menu, the way the menu's own quick start does.
                let at = &spec.start;
                std::fs::write(
                    cache.join("Lua/stagehand-solo.txt"),
                    format!("{}\n{}\n{}\n{}\n{}\n", at.map, at.x, at.y, at.z, spec.seed),
                )?;
                // A Lua reload loses its local latch; only this new private cache can arm the solo bootstrap.
                std::fs::write(cache.join("Lua/stagehand-solo-phase.txt"), "armed\n")?;
                // Where the game's own server reads its sandbox file, so the fixture reads it the server's way.
                std::fs::create_dir_all(cache.join("Server"))?;
                std::fs::write(cache.join("Server/stagehand_SandboxVars.lua"), &spec.sandbox)?;
                String::new()
            } else {
                let (user, pass) = if let Some(account) = accounts.get(n as usize) {
                    account.clone()
                } else if n == 0 {
                    (admin.clone(), password.clone())
                } else {
                    (format!("labplayer{n}"), token()?)
                };
                std::fs::write(
                    cache.join("Lua/stagehand-connect.txt"),
                    format!("127.0.0.1\n{port}\n{user}\n{pass}\n"),
                )?;
                user
            };
            // A fixed tick is 1/60 s a frame: the game's frame limiter then runs one frame a pass of its loop.
            let frame_rate = if spec.tick == Tick::Wall { "" } else { "frameRate=60\n" };
            // With no display, software OpenGL keeps every texture in the machine's memory: the game's own texture
            // compression (an option any player has) keeps them at a fraction of the size, for a slower load.
            let textures = if spec.no_display { "textureCompression=true\n" } else { "" };
            std::fs::write(
                cache.join("options.ini"),
                format!(
                    "version=8\nwidth={}\nheight={}\nfullScreen=false\nborderless=false\ntutorialDone=true\n\
                     doneNewSaveFolder=true\nshowFirstTimeSneakTutorial=false\nshowFirstTimeSearchTutorial=false\nshowSurvivalGuide=false\n{frame_rate}{textures}{LOW_GRAPHICS}{terms}",
                    spec.window.0, spec.window.1
                ),
            )?;
            std::fs::write(cache.join("mods/reset-mods-42_00.txt"), "disposable lab cache\n")?;
            let menu: String = ids.iter().map(|id| format!("    mod = {id},\n")).collect();
            std::fs::write(
                cache.join("mods/default.txt"),
                format!("VERSION = 1,\nmods\n{{\n{menu}}}\nmaps\n{{\n}}\n"),
            )?;
            let mut java = game::java(game, &limits);
            private_game_home(&mut java, &cache)?;
            #[cfg(target_os = "linux")]
            let aliases = renderer
                .as_ref()
                .map(|r| r.install(n, &mut java, &game::library_path(game)))
                .transpose()
                .map_err(refuse_renderer)?;
            if spec.no_display {
                java.env_remove("DISPLAY")
                    .env_remove("WAYLAND_DISPLAY")
                    .env("LIBGL_ALWAYS_SOFTWARE", "1")
                    .env("LP_NUM_THREADS", "1");
            } else {
                if spec.software_gl {
                    java.env("__GLX_VENDOR_LIBRARY_NAME", "mesa")
                        .env("LIBGL_ALWAYS_SOFTWARE", "1")
                        .env("GALLIUM_DRIVER", "llvmpipe")
                        .env("LP_NUM_THREADS", "1");
                }
                java.env("DISPLAY", session.displays.last().cloned().unwrap_or_default());
                #[cfg(target_os = "linux")]
                if let Some(frame) = session.frames.get(n as usize) {
                    frame.configure_client(&mut java);
                }
            }
            java.args([
                &format!("-Xms{}m", spec.client_heap_mb.min(1024)),
                &format!("-Xmx{}m", spec.client_heap_mb),
                "-Dzomboid.steam=0",
                "-Djava.awt.headless=true",
            ])
            .arg(private_tmp(&cache)?)
            .arg(gc_log_option(&dir.join(format!("{source}-gc.log")))?);
            if let Some(jar) = &agent_jar {
                if spec.require_lockstep {
                    java.arg("-Dstagehand.requireLockstep=true");
                }
                // The agent's jar joins the class path, so its no-display main class is found too.
                let display = if spec.no_display { ",display=none" } else { "" };
                java.arg(format!(
                    "-javaagent:{}={}{display},dice={}",
                    jar.display(),
                    spec.tick.agent_options(),
                    spec.dice_seed()
                ));
            }
            let main = if spec.no_display { agent::HEADLESS_MAIN } else { "zombie.gameStates.MainScreenState" };
            java.args(["-cp", ".:projectzomboid.jar", main]).arg(format!("-cachedir={}", cache.display())).args([
                "-nosteam",
                "-nosound",
                "-novoip",
                "-modfolders",
                "mods",
            ]);
            if spec.debug {
                java.arg("-debug");
            }
            let (mut command, enforcement) = guard::prepare(&java, &limits);
            // As for the server, both streams must append so a later write cannot overwrite an earlier one.
            let (output, out, err) = OwnerOutput::client(dir.join(format!("{source}.log")), spec.no_display)?;
            command.stdin(Stdio::null()).stdout(out).stderr(Stdio::from(err));
            #[cfg(target_os = "linux")]
            let mut live_witness = None;
            #[cfg(target_os = "linux")]
            if spec.no_display {
                let aliases = aliases.ok_or_else(|| Refused("missing no-display renderer aliases".into()))?;
                if let Some(expected) = spec.osmesa_witness.as_deref() {
                    let (receipt, witness) =
                        aliases.witness(&command, expected, || session.check_alive()).map_err(refuse_renderer)?;
                    live_witness = Some(witness);
                    session.log.emit("lab", "renderer-witness", receipt);
                    if session.log.write_error().is_some() {
                        return Err(Refused("could not record the renderer witness".into()).into());
                    }
                    session.check_alive()?;
                }
                aliases.verify(&command).map_err(refuse_renderer)?;
            }
            Interrupted::check()?;
            #[cfg(target_os = "linux")]
            if let Some(witness) = live_witness {
                witness.recheck().map_err(refuse_renderer)?;
            }
            let client = command.spawn().context("start a client")?;
            session.groups.lock().expect("lock").push((client.id(), guard::start_time(client.id())));
            session.log.emit(
                "lab",
                "spawn",
                json!({ "what": source, "pid": client.id(), "user": user, "enforcement": enforcement.to_string() }),
            );
            session.others.push((source.clone(), client));
            let (log, state, done) = (session.log.clone(), session.state.clone(), session.done.clone());
            let (console, full) = (cache.join("console.txt"), dir.join(format!("{source}-full.log")));
            let thread_source = source.clone();
            session
                .threads
                .push(std::thread::spawn(move || follow(console, full, output, thread_source, log, state, done)));
            session.record(port)?;
            session.wait_progressing(&source, Side::Client(n))?;
            early_fatal(&dir.join(format!("{source}.log")), &source, &session.log, &session.state);
            session.check_alive()?;
            if spec.tick != Tick::Wall {
                // The fixed tick, seen from the game's own Lua: a game that came up on the wall clock is not this run.
                let ack = session.send(Side::Client(n), "tick", Duration::from_secs(120))?;
                if !ack.ok || !agent::tick_took(spec.tick, &ack.result) {
                    let why =
                        format!("{source} came up without the fixed tick asked for ({}): {}", spec.tick, ack.result);
                    return Err(Refused(why).into());
                }
                session.log.emit(
                    "lab",
                    "tick",
                    json!({ "what": source, "asked": spec.tick.to_string(), "clock": ack.result }),
                );
            }
        }
        Interrupted::check()?;
        session._held.finish_boot();
        session.log.emit("lab", "session-ready", json!({ "clients": spec.clients }));
        Ok(Ok(session))
    }

    /// Per-client observations at readiness, in launch order. A server-only session has none.
    pub fn client_readiness(&self) -> &[ClientReady] {
        &self.client_readiness
    }

    fn record(&self, port: u16) -> Result<()> {
        let pids: Vec<Value> = self
            .others
            .iter()
            .map(|(what, c)| json!({ "what": what, "pid": c.id(), "start": guard::start_time(c.id()) }))
            .collect();
        let owner = std::process::id();
        let state = json!({
            "owner_pid": owner, "owner_start": guard::start_time(owner),
            "server_pid": self.server.as_ref().map(|s| s.id()),
            "server_start": self.server.as_ref().and_then(|s| guard::start_time(s.id())),
            "others": pids, "port": port, "evidence": self.dir,
        });
        std::fs::write(self.dir.join("session.json"), serde_json::to_string_pretty(&state)? + "\n")?;
        Ok(())
    }

    /// Wait until client `n` is in the game. The loading screen waits for a click, and reads the mouse once per
    /// (slow, software) frame, so the lab holds a press on the client's own display for longer than a frame.
    /// Wait until `side` is up (the server started, or a client in the game), for as long as the process keeps
    /// using processor time: a lab run at the lowest priority on a busy machine can take many minutes to start, and
    /// only a process that has done nothing for five minutes (or not started within an hour) is given up on.
    fn wait_progressing(&mut self, what: &str, side: Side) -> Result<()> {
        const STILL: Duration = Duration::from_secs(300);
        const AT_MOST: Duration = Duration::from_secs(3600);
        let pid = match side {
            Side::Server => self.server_pid()?,
            Side::Client(n) => {
                self.others.iter().find(|(w, _)| *w == format!("client{n}")).map(|(_, c)| c.id()).unwrap_or(0)
            }
        };
        let started = Instant::now();
        let (mut ticks, mut moved) = (guard::cpu_ticks(pid), Instant::now());
        loop {
            self.check_alive()?;
            let state = self.state.clone();
            let source = side.source();
            let up = wait_until(&state, Duration::from_secs(5), |s| match side {
                Side::Server => s.flags.contains(&(source.clone(), "started")).then_some(None),
                Side::Client(_) => s.ready.get(&source).copied(),
            });
            Interrupted::check()?;
            if let Some(line) = self.state.0.lock().ok().and_then(|s| s.fatal.get(&side.source()).cloned()) {
                return Err(fatal_error(what, &line));
            }
            if let Ok(fps) = up {
                let after_ms = started.elapsed().as_millis() as u64;
                let mut ready = json!({ "what": what, "after_ms": after_ms });
                if let Side::Client(client) = side {
                    if let Some(fps) = fps {
                        ready["fps"] = json!(fps);
                    }
                    self.client_readiness.push(ClientReady { client, after_ms, fps });
                }
                self.log.emit("lab", "up", ready);
                return Ok(());
            }
            let now = guard::cpu_ticks(pid);
            if now != ticks {
                ticks = now;
                moved = Instant::now();
            }
            if moved.elapsed() > STILL {
                bail!("{what} used no processor time for {} s", STILL.as_secs());
            }
            if started.elapsed() > AT_MOST {
                bail!("{what} was not up within {} s", AT_MOST.as_secs());
            }
            if let Side::Client(n) = side {
                self.click_through(n);
            }
        }
    }

    /// The loading screen waits for a click, and reads the mouse once per (slow, software) frame: once the client has
    /// loaded, hold a press on its own display for longer than a frame.
    fn click_through(&mut self, n: u32) {
        let source = format!("client{n}");
        // A client with no display answers the loading screen itself (the lab's agent).
        let Some(display) = self.displays.get(n as usize).cloned() else { return };
        let loaded = self.state.0.lock().map(|s| s.flags.contains(&(source.clone(), "loaded"))).unwrap_or(false);
        if loaded {
            let (w, h) = self.window;
            let tool = || {
                let mut command = Command::new("xdotool");
                command.env("DISPLAY", &display);
                #[cfg(target_os = "linux")]
                if let Some(frame) = self.frames.get(n as usize) {
                    frame.configure_client(&mut command);
                }
                command
            };
            let _ = tool().args(["mousemove", &(w / 2).to_string(), &(h / 2).to_string(), "mousedown", "1"]).status();
            std::thread::sleep(Duration::from_millis(1500));
            let _ = tool().args(["mouseup", "1"]).status();
        }
    }

    /// The first side that said it cannot go on, and what it said.
    fn fatal(&self) -> Option<(String, String)> {
        self.state.0.lock().ok().and_then(|s| s.fatal.iter().next().map(|(k, v)| (k.clone(), v.clone())))
    }

    /// The server's process, or why there is none.
    fn server_pid(&self) -> Result<u32> {
        self.server.as_ref().map(|s| s.id()).context("a single-player session has no server")
    }

    /// Shut down exactly as on drop, then inspect the workers' final verdict. Intentional child exits
    /// are expected here, but a guard stop or fatal console line must not disappear behind a passing last step.
    pub fn finish(self) -> Option<ShutdownIssue> {
        let state = Arc::clone(&self.state);
        drop(self);
        if guard::interrupted() {
            return Some(ShutdownIssue::Stopped("interrupted".into()));
        }
        let Ok(state) = state.0.lock() else {
            return Some(ShutdownIssue::Failed("session worker state unavailable".into()));
        };
        if let Some(reason) = &state.stopped {
            return Some(ShutdownIssue::Stopped(reason.clone()));
        }
        state.fatal.iter().next().map(|(source, line)| ShutdownIssue::Failed(fatal_error(source, line).to_string()))
    }

    /// Whether the session is still whole: not stopped by the guard, and every process it started still running.
    pub fn health(&mut self) -> Result<()> {
        self.check_alive()
    }

    fn check_alive(&mut self) -> Result<()> {
        Interrupted::check()?;
        if let Some(reason) = self.state.0.lock().ok().and_then(|s| s.stopped.clone()) {
            bail!("the session was stopped: {reason}");
        }
        // A side that said it cannot go on (the lab's agent refusing the game's code, a world that would not start)
        // ends the session whenever it says so, not only while it starts.
        if let Some((source, line)) = self.fatal() {
            return Err(fatal_error(&source, &line));
        }
        if let Some(server) = &mut self.server
            && let Some(status) = server.try_wait()?
        {
            bail!("the server exited: {status}");
        }
        for (what, child) in &mut self.others {
            if let Some(status) = child.try_wait()? {
                // A client that exited before READY may have refused the game from the JVM's output,
                // before its game console existed. Preserve that diagnosis instead of retrying a refusal.
                if what.starts_with("client") {
                    early_fatal(&self.dir.join(format!("{what}.log")), what, &self.log, &self.state);
                    if let Some(line) = self.state.0.lock().ok().and_then(|s| s.fatal.get(what).cloned()) {
                        return Err(fatal_error(what, &line));
                    }
                }
                bail!("{what} exited: {status}");
            }
        }
        Ok(())
    }

    fn cache(&self, side: Side) -> PathBuf {
        match side {
            Side::Server => self.dir.join("server-cache"),
            Side::Client(n) => self.dir.join(format!("client{n}-cache")),
        }
    }

    pub(crate) fn pending_ack(&self) -> Option<PendingAck> {
        self.pending_ack
    }

    /// Send one command to a side and wait for a matching answer within its acknowledgement deadline.
    pub fn send(&mut self, side: Side, line: &str, timeout: Duration) -> Result<Ack> {
        Interrupted::check()?;
        side.check_clients(self.clients)?;
        if side == Side::Server && self.server.is_none() {
            bail!("a single-player session has no server: send to client0");
        }
        let now = events::now_ms() as u64;
        self.seq = (self.seq + 1).max(now);
        let seq = self.seq;
        let path = self.cache(side).join("Lua/stagehand-cmd.txt");
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, format!("{seq} {line}\n"))?;
        let source = side.source();
        let asked = line.split_whitespace().next().unwrap_or("");
        let state = self.state.clone();
        let waiting = AckWait::publish(&state, source.clone(), seq, asked, timeout, || std::fs::rename(&tmp, &path))?;
        // Keep delivery uncertainty separate from errors: a health check can replace the reported error, but it
        // cannot retract a written command. Failures before rename do not mark a new command as outstanding.
        self.pending_ack = Some(PendingAck { side, seq });
        self.log.emit("lab", "send", json!({ "to": source, "seq": seq, "line": line }));
        loop {
            self.check_alive()?;
            let cutoff = ack_poll_cutoff(Instant::now(), waiting.deadline);
            match wait_until_at(&state, cutoff, |s| s.active_ack.as_ref()?.first.clone()) {
                Ok(ack) => {
                    self.pending_ack = None;
                    return Ok(Ack {
                        seq,
                        ok: ack.ok,
                        verb: ack.verb,
                        result: ack.result,
                        round_trip: waiting.started.elapsed(),
                    });
                }
                Err(e) if !e.is::<WaitExpired>() => return Err(e),
                Err(_) if cutoff == waiting.deadline => {
                    self.check_alive()?;
                    return Err(UnansweredCommand(format!(
                        "{source} did not answer `{line}` within {} s",
                        timeout.as_secs()
                    ))
                    .into());
                }
                Err(_) => {}
            }
        }
    }

    /// Wait until the server answers a command, for as long as it is still at work: the rule `wait_progressing`
    /// holds a start to (still for five minutes, or an hour in all, and it is given up).
    fn wait_answering(&mut self) -> Result<()> {
        const STILL: Duration = Duration::from_secs(300);
        const AT_MOST: Duration = Duration::from_secs(3600);
        let pid = self.server_pid()?;
        let started = Instant::now();
        let (mut ticks, mut moved) = (guard::cpu_ticks(pid), Instant::now());
        loop {
            match self.send(Side::Server, "ping", Duration::from_secs(5)) {
                Ok(_) => return Ok(()),
                Err(e) if !e.is::<UnansweredCommand>() => return Err(e),
                Err(_) => {}
            }
            let now = guard::cpu_ticks(pid);
            if now != ticks {
                (ticks, moved) = (now, Instant::now());
            }
            if moved.elapsed() > STILL {
                bail!("the server did nothing for {} s and answered nothing", STILL.as_secs());
            }
            if started.elapsed() > AT_MOST {
                bail!("the server answered nothing in {} s", AT_MOST.as_secs());
            }
        }
    }

    fn prepare_account(&mut self, user: &str, password: &str, role: &str) -> Result<()> {
        let timeout = Duration::from_secs(60);
        let check = self.send(Side::Server, &format!("check-account {role} {user}"), timeout)?;
        if !check.ok {
            return Err(
                Refused(format!("the server refused account {user:?} with role {role:?}: {}", check.result)).into()
            );
        }
        // Grant the role only after the server has stored the password. Its role command alone creates an unclaimed account.
        self.console_confirm(
            &format!("adduser \"{user}\" {password}"),
            &format!("User {user} created with password"),
            timeout,
        )?;
        self.console_confirm(
            &format!("setaccesslevel \"{user}\" {role}"),
            &format!("User {user} is now {role}"),
            timeout,
        )
    }

    fn console_confirm(&mut self, command: &str, expected: &str, timeout: Duration) -> Result<()> {
        Interrupted::check()?;
        let stdout = File::open(self.dir.join("server.log"))?;
        let mut answer = ConsoleConfirmation::at_end(stdout)?;
        let deadline =
            Instant::now().checked_add(timeout).context("server console confirmation timer would overflow")?;
        self.write_console(command)?;
        answer.wait(expected, deadline, timeout, || self.check_alive(), Instant::now)
    }

    /// Write a line to the dedicated server's own console (its admin commands: `setTimeSpeed 100`, `save`, ...).
    pub fn console(&self, line: &str) -> Result<()> {
        self.write_console(line)?;
        self.log.emit("lab", "console", json!({ "line": line }));
        Ok(())
    }

    fn write_console(&self, line: &str) -> Result<()> {
        if self.server.is_none() {
            bail!("a single-player session has no server and no server console");
        }
        let mut stdin = self.stdin.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
        let stdin = stdin.as_mut().context("the server's console is closed")?;
        stdin.write_all(format!("{line}\n").as_bytes())?;
        stdin.flush()?;
        Ok(())
    }

    /// Ask the server to set its native clock multiplier. Success means that a correlated clock reply reported a
    /// multiplier within a factor of two, not that world time or game mechanics advanced at that rate.
    pub fn speed(&mut self, multiplier: u64) -> Result<Ack> {
        Interrupted::check()?;
        self.console(&format!("setTimeSpeed {multiplier}"))?;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(30);
        let mut left = deadline.saturating_duration_since(Instant::now());
        let (ack, reached) = loop {
            anyhow::ensure!(!left.is_zero(), "server speed confirmation expired before a clock query");
            let ack = self.send(Side::Server, "clock", left)?;
            left = deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() && clock_reports_speed(&ack, multiplier) {
                break (ack, true);
            }
            if !left.is_zero() {
                std::thread::sleep(left.min(Duration::from_millis(250)));
                left = deadline.saturating_duration_since(Instant::now());
            }
            if left.is_zero() {
                break (ack, false);
            }
        };
        self.log.emit(
            "lab",
            "speed",
            json!({ "asked": multiplier, "clock": ack.result, "reached": reached, "after_ms": started.elapsed().as_millis() as u64 }),
        );
        Ok(finish_speed(ack, reached))
    }

    /// Serve other stagehand processes' requests (`<evidence>/control/*.req`, each `<target> <line>`, target `server`,
    /// `client<N>`, `console` or `lab`) until a `lab stop`, the guard stops the session, a process ends, the lab is
    /// interrupted, or no request has come for `locks.idle_s` while another project's run waits in line for a slot.
    /// Answers go to the matching `*.res` as JSON.
    pub fn serve(&mut self) -> Result<Served> {
        let control = self.dir.join("control");
        let project = machine::queue::this_project();
        let mut idle = self.idle.map(IdleWatch::new);
        let ended = |owner: &Self, why: String, stopped: bool| {
            if !stopped {
                owner.note_closed(&why);
            }
            Ok(Served { why, stopped })
        };
        loop {
            if guard::interrupted() {
                return ended(self, "interrupted".into(), false);
            }
            // A side's fatal line fails the session (an error, exit 1): what it ran is not what was asked for.
            if let Some((source, line)) = self.fatal() {
                return Err(fatal_error(&source, &line));
            }
            if let Err(e) = self.check_alive() {
                return ended(self, e.to_string(), false);
            }
            let requests = pending_requests(&control)?;
            // Idle only with nothing asked of it: a request already waiting is served first.
            if requests.is_empty()
                && let Some(watch) = idle.as_mut()
                && watch.due(Instant::now())
            {
                let close =
                    machine::lock::wanted_by_another(&self.machine, &project, self.memory_gib()).and_then(|wanted| {
                        let Some((next, releasing)) = wanted else { return Ok(None) };
                        let why = idle_stop(watch.idle, &next);
                        Ok(close_if_quiet(&control, &why)?.then_some((why, releasing)))
                    });
                match close {
                    Ok(Some((why, releasing))) => {
                        self.log.emit("lab", "idle-stop", json!({ "reason": why, "idle_s": watch.idle.as_secs() }));
                        self.releasing = Some(releasing);
                        return ended(self, why, true);
                    }
                    Ok(None) => {}
                    // Never stopped on a guess: the line could not be read this time.
                    Err(e) => self.log.emit("lab", "idle-look-failed", json!({ "error": format!("{e:#}") })),
                }
            }
            for path in requests {
                if guard::interrupted() {
                    return ended(self, "interrupted".into(), false);
                }
                // Claimed before it is carried out: a sender that gives up waiting can then tell it was started.
                let running = path.with_extension("run");
                if std::fs::rename(&path, &running).is_err() {
                    continue;
                }
                let text = std::fs::read_to_string(&running).unwrap_or_default();
                let (target, line) = request_parts(&text);
                let answer = match (target, line) {
                    ("lab", "stop") => {
                        let end = ended(self, "stopped on request".into(), false);
                        // This command was already claimed, so its sender can still receive its answer.
                        write_answer(&path, true, "stopping");
                        let _ = std::fs::remove_file(&running);
                        return end;
                    }
                    ("lab", l) if l.starts_with("speed ") => match l[6..].trim().parse::<u64>() {
                        Ok(n) => self.speed(n).map(|a| (a.ok, a.result)),
                        Err(_) => Ok((false, "speed <whole multiplier>".into())),
                    },
                    ("lab", "status") => {
                        Ok((true, format!("clients={} evidence={}", self.clients, self.dir.display())))
                    }
                    #[cfg(target_os = "linux")]
                    ("lab", l) if l.split_whitespace().next() == Some("screenshot") => Ok(self.screenshot(l)),
                    ("console", l) => self.console(l).map(|_| (true, "sent".into())),
                    (t, l) => match Side::parse(t) {
                        Some(side) => self.send(side, l, Duration::from_secs(120)).map(|a| (a.ok, a.result)),
                        None => Ok((false, format!("no target `{t}` (server, client<N>, console, lab)"))),
                    },
                };
                match answer {
                    Ok((ok, result)) => write_answer(&path, ok, &result),
                    Err(e) => write_answer(&path, false, &format!("{e:#}")),
                }
                // Keep the claim until its corresponding answer has been published.
                let _ = std::fs::remove_file(&running);
                // Quiet is counted from when a request is done, not from when it came.
                if let Some(watch) = idle.as_mut() {
                    watch.busy(Instant::now());
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Session {
    #[cfg(target_os = "linux")]
    fn screenshot(&mut self, line: &str) -> (bool, String) {
        let Some(n) = screenshot::client_target(line) else {
            return screenshot::failure("usage", "screenshot client<N>");
        };
        if n >= self.clients {
            return screenshot::failure("unknown_client", format!("there is no client{n}"));
        }
        if self.displays.is_empty() {
            return screenshot::failure("no_display", "this client has no display to capture");
        }
        if self.screenshot_output.is_none() {
            return screenshot::failure("capture_disabled", "start the session with --screenshots");
        }
        if let Err(error) = self.health() {
            return screenshot::failure("session_ended", error);
        }
        let Some(frame) = self.frames.get(n as usize) else {
            return screenshot::failure("framebuffer_unavailable", "no pinned framebuffer for this client");
        };
        let bytes = match frame.capture() {
            Ok(bytes) => bytes,
            Err(error) => return screenshot::failure("framebuffer_unavailable", format!("{error:#}")),
        };
        if let Err(error) = self.health() {
            return screenshot::failure("session_ended", error);
        }
        let output = self.screenshot_output.as_ref().expect("checked screenshot output");
        let staged = match output.stage(&bytes) {
            Ok(staged) => staged,
            Err(error) => return screenshot::failure("artifact_io", format!("{error:#}")),
        };
        drop(bytes);
        // A slow copy, disk flush or digest must not turn a stopped session into a successful screenshot.
        if let Err(error) = self.health() {
            return screenshot::failure("session_ended", error);
        }
        let output = self.screenshot_output.as_mut().expect("checked screenshot output");
        let receipt = match output.publish(n, &self.frames[n as usize], staged) {
            Ok(receipt) => receipt,
            Err(error) => return screenshot::failure("artifact_io", format!("{error:#}")),
        };
        if let Err(error) = self.health() {
            return screenshot::failure("session_ended", error);
        }
        self.log.emit("lab", "screenshot", receipt.clone());
        (true, receipt.to_string())
    }

    /// Sum the owned process residents once, in GiB. This estimates idle-release headroom; sharing means it
    /// is not the reclaimable memory or a kernel peak.
    fn memory_gib(&self) -> f64 {
        let mut probe = memory::Probe::new();
        let procs: Vec<(u32, Option<u64>)> = self.groups.lock().map(|g| g.clone()).unwrap_or_default();
        let roots: Vec<u32> = procs.iter().filter(|p| owned_group(p)).map(|p| p.0).collect();
        let bytes: u64 = probe.process_residents(roots).values().sum();
        bytes as f64 / memory::GIB
    }
}

/// When an idle session looks whether another project wants its slot: once it has been quiet for `idle` since its last
/// request was done, and then every few seconds.
struct IdleWatch {
    idle: Duration,
    quiet_since: Instant,
    looked: Option<Instant>,
}

impl IdleWatch {
    const EVERY: Duration = Duration::from_secs(5);

    fn new(idle: Duration) -> IdleWatch {
        IdleWatch { idle, quiet_since: Instant::now(), looked: None }
    }

    fn busy(&mut self, now: Instant) {
        self.quiet_since = now;
        self.looked = None;
    }

    fn due(&mut self, now: Instant) -> bool {
        let due = now.duration_since(self.quiet_since) >= self.idle
            && self.looked.is_none_or(|at| now.duration_since(at) >= Self::EVERY);
        if due {
            self.looked = Some(now);
        }
        due
    }
}

fn pending_requests(control: &Path) -> Result<Vec<PathBuf>> {
    let mut requests: Vec<PathBuf> = std::fs::read_dir(control)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "req"))
        .collect();
    requests.sort();
    Ok(requests)
}

/// How long a sender tries to hand a request to an owner; its wait for an answer starts once it is sent.
const REQUEST_ADMISSION_WAIT: Duration = Duration::from_secs(2);

/// Both sides use this one lock to admit a request or close the session. Keep the lock file in place: dropping the
/// returned handle lets the next process in, even if this one died.
fn control_admission(control: &Path, within: Duration) -> Result<Option<File>> {
    let path = control.join("admission.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let until = Instant::now() + within;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e).with_context(|| format!("lock {}", path.display())),
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(left.min(Duration::from_millis(20)));
    }
}

/// Publish a close reason only while holding the admission lock and with no waiting request.
fn close_if_quiet(control: &Path, why: &str) -> Result<bool> {
    let Some(_admission) = control_admission(control, Duration::ZERO)? else { return Ok(false) };
    if !pending_requests(control)?.is_empty() || guard::interrupted() {
        return Ok(false);
    }
    crate::lua::write_whole(&control.join("closed"), why)?;
    Ok(true)
}

/// Why a session quiet for `idle` gives up its slot to `next`.
fn idle_stop(idle: Duration, next: &machine::queue::Waiter) -> String {
    format!(
        "idle: no request for {} while pid {} ({}) of {} waited for a slot",
        span(idle.as_secs()),
        next.pid,
        next.program,
        next.project.name
    )
}

/// A length of time as people say it: seconds up to two minutes, then minutes (and the seconds left over, if any).
pub fn span(secs: u64) -> String {
    match (secs / 60, secs % 60) {
        _ if secs < 120 => format!("{secs} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

fn write_answer(request: &Path, ok: bool, result: &str) {
    let path = request.with_extension("res");
    let tmp = request.with_extension("restmp");
    let _ = std::fs::write(&tmp, json!({ "ok": ok, "result": result }).to_string());
    let _ = std::fs::rename(&tmp, &path);
}

/// Only consider the process the session started; its number can be reused after exit.
fn owned_group((pid, start): &(u32, Option<u64>)) -> bool {
    start.is_some() && guard::start_time(*pid) == *start
}

/// The session's watchdog: the machine's memory lines and the per-run cap, for the whole session at once.
fn watch(
    limits: Limits,
    log: Arc<EventLog>,
    state: State,
    done: Arc<AtomicBool>,
    groups: Groups,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
) {
    let mut probe = memory::Probe::new();
    let mut kill_at: Option<Instant> = None;
    let mut killed = false;
    let mut memory = machine::MemoryWatch::new(&limits);
    #[cfg(target_os = "linux")]
    let mut resources = resources::Resources::default();
    let kill_all = |groups: &Groups| {
        for p in groups.lock().map(|g| g.clone()).unwrap_or_default().iter().filter(|p| owned_group(p)) {
            guard::signal_group(p.0, true);
        }
    };
    while !done.load(Ordering::SeqCst) {
        let stopped = state.0.lock().map(|s| s.stopped.is_some()).unwrap_or(true);
        if !stopped {
            let available = probe.available_gib();
            let procs: Vec<(u32, Option<u64>)> = groups.lock().map(|g| g.clone()).unwrap_or_default();
            let pids: Vec<u32> = procs.iter().filter(|p| owned_group(p)).map(|p| p.0).collect();
            let mut found: Option<(machine::Stop, bool)> = None;
            match memory.judge(&limits, available, false) {
                machine::Verdict::Kill { below_gib } => {
                    found = Some((machine::Stop::Critical { available_gib: available, below_gib }, true));
                }
                machine::Verdict::Stop { below_gib } => {
                    found = Some((machine::Stop::Low { available_gib: available, below_gib }, false));
                }
                machine::Verdict::Fine => {
                    if let Some(max) = limits.run_max_gib {
                        let used: u64 = probe.process_residents(pids.iter().copied()).values().sum();
                        let used = used as f64 / memory::GIB;
                        if used > max {
                            found = Some((machine::Stop::Cap { used_gib: used, max_gib: max }, false));
                        }
                    }
                }
            }
            #[cfg(target_os = "linux")]
            if found.is_none() {
                resources.sample(&log, &procs);
            }
            if let Some((stop, at_once)) = found {
                log.emit("lab", "guard-stop", json!({ "reason": stop.to_string(), "at_once": at_once }));
                if let Ok(mut s) = state.0.lock() {
                    s.stopped = Some(stop.to_string());
                }
                state.1.notify_all();
                if at_once {
                    for p in &pids {
                        guard::signal_group(*p, true);
                    }
                    killed = true;
                } else {
                    // (Never waiting on the console: a server that stopped reading it must not hold up the stop.)
                    // The server, the first group, is asked through its console; every other group (all of them in a
                    // single-player session, which has no server) is signalled.
                    let mut asked_server = false;
                    if let Ok(mut i) = stdin.try_lock()
                        && let Some(i) = i.as_mut()
                    {
                        let _ = i.write_all(b"quit\n");
                        let _ = i.flush();
                        asked_server = true;
                    }
                    for p in pids.iter().filter(|p| !asked_server || procs.first().is_none_or(|s| s.0 != **p)) {
                        guard::signal_group(*p, false);
                    }
                    kill_at = Some(Instant::now() + limits.grace);
                }
            }
        } else if !killed {
            // Being stopped: killed at once should memory fall below the kill line, else when the grace is out.
            let available = probe.available_gib();
            if let machine::Verdict::Kill { below_gib } = memory.judge(&limits, available, true) {
                let stop = machine::Stop::Critical { available_gib: available, below_gib };
                log.emit("lab", "guard-stop", json!({ "reason": stop.to_string(), "at_once": true }));
                kill_all(&groups);
                killed = true;
                kill_at = None;
            } else if kill_at.is_some_and(|t| Instant::now() >= t) {
                kill_all(&groups);
                killed = true;
                kill_at = None;
            }
        }
        std::thread::park_timeout(limits.poll);
    }
}

/// Stop a process the session started, and whatever is left of its process group (a launcher's workers, say).
fn stop_child(child: &mut Child, grace: Duration) {
    if child.try_wait().ok().flatten().is_none() {
        guard::signal_group(child.id(), false);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline && child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(200));
        }
        if child.try_wait().ok().flatten().is_none() {
            guard::signal_group(child.id(), true);
            let _ = child.wait();
        }
    }
    guard::end_group(child.id());
}

impl Session {
    /// Say why the owner no longer takes requests. Only this owner publishes the marker: the first reason stays.
    fn note_closed(&self, why: &str) {
        let closed = self.dir.join("control/closed");
        // Explicit exit, unlike yielding to an idle waiter, never waits for admission.
        if !closed.exists()
            && let Err(e) = crate::lua::write_whole(&closed, why)
        {
            self.log.emit("lab", "control-close-failed", json!({ "reason": why, "error": format!("{e:#}") }));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let interrupted = guard::interrupted();
        if self.releasing.is_none() {
            self.note_closed(if interrupted { "interrupted" } else { "owner finished" });
        }
        // An interrupted server still booting may not read its console. Signal it directly; a ready server still
        // gets its own quit so it can save the world before ending.
        let can_quit =
            !interrupted || self.state.0.lock().is_ok_and(|s| s.flags.contains(&("server".into(), "started")));
        // Clients first, then the server through its own `quit` where ready, then the displays.
        for (what, child) in self.others.iter_mut().filter(|(w, _)| w.starts_with("client")) {
            stop_child(child, Duration::from_secs(10));
            self.log.emit("lab", "stopped", json!({ "what": what }));
        }
        if can_quit && self.server.is_some() {
            let _ = self.console("quit");
        }
        if let Some(server) = &mut self.server {
            if can_quit {
                let deadline = Instant::now() + Duration::from_secs(30);
                while Instant::now() < deadline && server.try_wait().ok().flatten().is_none() {
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            stop_child(server, Duration::from_secs(10));
        }
        for (_, child) in self.others.iter_mut() {
            stop_child(child, Duration::from_secs(5));
        }
        self.done.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            t.thread().unpark();
            let _ = t.join();
        }
        self.log.emit("lab", "session-end", json!({}));
    }
}

fn request_parts(request: &str) -> (&str, &str) {
    // Strip only ASCII framing. Unicode whitespace can be part of an explicit account's name.
    let text = request.trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    text.split_once(' ').unwrap_or((text, ""))
}

fn request_artifact_exists(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn require_unused_request_stem(request: &Path) -> Result<()> {
    // Check in owner transition order: req -> run, then restmp -> res before the run marker is removed.
    for extension in ["req", "run", "restmp", "res"] {
        let path = request.with_extension(extension);
        anyhow::ensure!(
            !request_artifact_exists(&path)?,
            "request submission name is occupied; the request was not sent"
        );
    }
    Ok(())
}

/// Ask the session that owns `dir` to carry out `target line` and wait for its answer.
pub fn request(dir: &Path, target: &str, line: &str, timeout: Duration) -> Result<(bool, String)> {
    let control = dir.join("control");
    if !control.is_dir() {
        bail!("no session in {}", dir.display());
    }
    // A session that has closed says why; a request it can no longer take is refused at once rather than left to time out.
    let closed = control.join("closed");
    let ended = || std::fs::read_to_string(&closed).ok().map(|why| format!("the session has ended: {}", why.trim()));
    if let Some(why) = ended() {
        bail!("{why}");
    }
    // Keep the queue's timestamp/PID sort prefix, but never use those reusable values as the response identity.
    let prefix = format!("{:020}-{}-", events::now_ms(), std::process::id());
    let mut staged = tempfile::Builder::new().prefix(&prefix).suffix(".reqtmp").rand_bytes(24).tempfile_in(&control)?;
    write!(staged, "{target} {line}")?;
    let staged = staged.into_temp_path();
    let request = staged.with_extension("req");
    let answer = request.with_extension("res");
    {
        let admission = control_admission(&control, timeout.min(REQUEST_ADMISSION_WAIT))?;
        if let Some(why) = ended() {
            bail!("{why}");
        }
        let _admission = admission.context("the session's request admission is busy; the request was not sent")?;
        require_unused_request_stem(&request)?;
        staged.persist(&request).map_err(|failure| failure.error).context("publish the session request")?;
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        // No answer, even at the right pathname, can settle a request the owner has not claimed.
        if matches!(request_artifact_exists(&request), Ok(false))
            && let Ok(text) = std::fs::read_to_string(&answer)
        {
            let _ = std::fs::remove_file(&answer);
            let v: Value = serde_json::from_str(&text)?;
            return Ok((v["ok"].as_bool().unwrap_or(false), v["result"].as_str().unwrap_or("").to_string()));
        }
        // An explicit exit or an older owner can close outside admission. Take back an unclaimed request then.
        if let Some(why) = ended()
            && std::fs::remove_file(&request).is_ok()
        {
            bail!("{why}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if std::fs::remove_file(&request).is_ok() {
        bail!("no answer within {} s, and it was never started (is the session still running?)", timeout.as_secs());
    }
    bail!("no answer within {} s; it was started, and its answer will be in {}", timeout.as_secs(), answer.display())
}

/// End the verified process groups in `session.json` when their owner is gone. Do not act on a reused PID.
#[cfg(target_os = "linux")]
pub fn stop_recorded(dir: &Path) -> Result<Vec<u32>> {
    let text = std::fs::read_to_string(dir.join("session.json")).context("read session.json")?;
    let v: Value = serde_json::from_str(&text)?;
    let pid_start = |pid: &Value, start: &Value| -> Result<Option<(u32, u64)>> {
        if pid.is_null() {
            return Ok(None);
        }
        let pid =
            pid.as_u64().and_then(|p| u32::try_from(p).ok()).filter(|&p| p > 1).context("invalid recorded PID")?;
        let start = start.as_u64().with_context(|| format!("no recorded start time for PID {pid}"))?;
        Ok(Some((pid, start)))
    };
    let (owner, birth) =
        pid_start(&v["owner_pid"], &v["owner_start"])?.context("session.json has no owner identity")?;
    // The CLI may have read an older state before choosing recovery. Never stop a living owner's groups here.
    anyhow::ensure!(!guard::process_is_live(owner, birth), "recorded session owner {owner} is still running");
    let mut recorded = Vec::new();
    if let Some(leader) = pid_start(&v["server_pid"], &v["server_start"])? {
        recorded.push(leader);
    }
    for other in v["others"].as_array().into_iter().flatten() {
        if let Some(leader) = pid_start(&other["pid"], &other["start"])? {
            recorded.push(leader);
        }
    }
    guard::stop_recorded_groups(&recorded)
}

#[cfg(not(target_os = "linux"))]
pub fn stop_recorded(_dir: &Path) -> Result<Vec<u32>> {
    bail!("recovering recorded game sessions needs Linux")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    fn demo_mod(root: &Path, id: &str, version: &str) -> PathBuf {
        std::fs::create_dir_all(root.join("42")).unwrap();
        std::fs::write(root.join("42/mod.info"), format!("id={id}\nmodversion={version}\n")).unwrap();
        root.to_path_buf()
    }

    #[test]
    fn a_mod_cache_id_is_one_literal_native_component() {
        for id in ["", ".", "..", "./Name", "Name/", "Name/.", "Group/Name", "/Name", "Name\0More"] {
            assert!(!literal_mod_cache_component(id), "{id:?}");
        }
        for id in ["Mod", "My Mód 名", "dot.filename", "Name;Suffix"] {
            assert!(literal_mod_cache_component(id), "{id:?}");
        }
        assert_eq!(literal_mod_cache_component(r"Group\Name"), std::path::MAIN_SEPARATOR != '\\');
    }

    #[test]
    fn mod_plan_checks_a_directory_name_before_installation() {
        let work = tempfile::tempdir().unwrap();
        let valid = demo_mod(&work.path().join("normal"), "My Mód 名", "1");
        assert_eq!(plan_mods(&[valid]).unwrap()[0].0, "My Mód 名");
        let invalid = demo_mod(&work.path().join("nested-name"), "Group/Name", "2");
        let err = plan_mods(&[invalid]).unwrap_err();
        assert!(err.is::<Refused>(), "{err:#}");
        assert!(err.to_string().contains("must be one literal directory name"));
    }

    #[test]
    fn mod_plan_refuses_even_distinct_folders_with_one_declared_id() {
        let root = tempfile::tempdir().unwrap();
        let a = demo_mod(&root.path().join("old"), "Demo", "1");
        let b = demo_mod(&root.path().join("new"), "Demo", "2");
        let err = plan_mods(&[a, b]).unwrap_err();
        assert!(err.is::<Refused>(), "{err:#}");
        assert!(err.to_string().contains("duplicate --mod Build 42 ID \"Demo\""));
        let fixture = demo_mod(&root.path().join("other"), FIXTURE_ID, "1");
        let err = plan_mods(&[fixture]).unwrap_err();
        assert!(err.is::<Refused>(), "{err:#}");
        assert!(err.to_string().contains("belongs to the lab's fixture"));
    }

    #[test]
    fn distinct_mods_keep_selection_order_in_each_cache() {
        let root = tempfile::tempdir().unwrap();
        let roots =
            [demo_mod(&root.path().join("first"), "Zulu", "1"), demo_mod(&root.path().join("second"), "Alpha", "2")];
        let planned = plan_mods(&roots).unwrap();
        let spec = Spec { clients: 2, ..Spec::default() };
        let evidence = root.path().join("multiplayer");
        assert_eq!(install_session_mods(&evidence, &spec, &planned, None).unwrap(), [FIXTURE_ID, "Zulu", "Alpha"]);
        for side in ["server-cache", "client0-cache", "client1-cache"] {
            let mods_dir = evidence.join(side).join("mods");
            assert_eq!(
                std::fs::read_to_string(mods_dir.join("Alpha/42/mod.info")).unwrap(),
                "id=Alpha\nmodversion=2\n"
            );
        }
    }

    #[test]
    fn only_the_relevant_mod_cache_is_staged_in_solo_and_server_only() {
        let root = tempfile::tempdir().unwrap();
        for (single_player, clients, present, absent) in
            [(true, 1, "client0-cache", "server-cache"), (false, 0, "server-cache", "client0-cache")]
        {
            let evidence = root.path().join(present);
            let spec = Spec { single_player, clients, ..Spec::default() };
            assert_eq!(install_session_mods(&evidence, &spec, &[], None).unwrap(), [FIXTURE_ID]);
            assert_eq!(game::mod_id(&evidence.join(present).join("mods").join(FIXTURE_ID)).unwrap(), FIXTURE_ID);
            assert!(!evidence.join(absent).exists());
        }
    }

    #[test]
    fn installed_mod_id_must_still_match_the_plan() {
        let root = tempfile::tempdir().unwrap();
        let roots = [demo_mod(&root.path().join("source"), "Demo", "1")];
        let planned = plan_mods(&roots).unwrap();
        demo_mod(&roots[0], "Changed", "2");
        let err = install_mods(&root.path().join("cache"), &planned).unwrap_err();
        assert!(err.is::<Refused>(), "{err:#}");
        assert!(err.to_string().contains("changed while preparing"));
    }

    #[test]
    fn client_mods_match_the_first_staged_bytes_even_after_a_same_id_edit() {
        let root = tempfile::tempdir().unwrap();
        let changing = demo_mod(&root.path().join("changing"), "Changing", "1");
        let steady = demo_mod(&root.path().join("steady"), "Steady", "1");
        let entry = "42/media/lua/shared/behavior.lua";
        for (dir, bytes) in [(&changing, b"return 'A'"), (&steady, b"return 'S'")] {
            let file = dir.join(entry);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        }
        std::fs::write(changing.join("only-first"), b"first").unwrap();
        let roots = [changing.clone(), steady];
        let planned = plan_mods(&roots).unwrap();
        let evidence = root.path().join("run");
        let staged = evidence.join("server-cache/mods");
        let ids = install_mods(&staged, &planned).unwrap();
        assert_eq!(ids, [FIXTURE_ID, "Changing", "Steady"]);
        assert_eq!(std::fs::read(staged.join("Changing").join(entry)).unwrap(), b"return 'A'");

        // The earlier cache is already copied. Keep both the mod ID and descriptor bytes exactly unchanged.
        std::fs::write(changing.join(entry), b"return 'B'").unwrap();
        std::fs::remove_file(changing.join("only-first")).unwrap();
        std::fs::write(changing.join("only-later"), b"later").unwrap();
        assert_eq!(
            std::fs::read(changing.join("42/mod.info")).unwrap(),
            std::fs::read(staged.join("Changing/42/mod.info")).unwrap()
        );

        copy_client_mods(&staged, &evidence, 2).unwrap();
        for n in 0..2 {
            let cache = evidence.join(format!("client{n}-cache/mods"));
            assert_eq!(std::fs::read(cache.join("Steady").join(entry)).unwrap(), b"return 'S'");
            assert_eq!(
                std::fs::read(cache.join("Changing").join(entry)).unwrap(),
                b"return 'A'",
                "the same Build 42 ID/version silently staged different Lua bytes"
            );
            assert_eq!(std::fs::read(cache.join("Changing/only-first")).unwrap(), b"first");
            assert!(!cache.join("Changing/only-later").exists());
            assert_eq!(game::mod_id(&cache.join(FIXTURE_ID)).unwrap(), FIXTURE_ID);
        }
        let client0 = evidence.join("client0-cache/mods/Changing").join(entry);
        std::fs::write(client0, b"return 'C'").unwrap();
        assert_eq!(std::fs::read(staged.join("Changing").join(entry)).unwrap(), b"return 'A'");
        assert_eq!(std::fs::read(evidence.join("client1-cache/mods/Changing").join(entry)).unwrap(), b"return 'A'");
    }

    #[test]
    fn a_standing_request_does_not_trim_a_unicode_account_name() {
        let line = "observe Base.Apple --to Lab [50%]  Friend\u{a0}";
        assert_eq!(request_parts(&format!("server {line}")), ("server", line));
        assert_eq!(request_parts(&format!("server {line}\r\n")), ("server", line));
        assert_eq!(request_parts(" \tlab stop \r\n"), ("lab", "stop"));
        assert_eq!(request_parts("client0 \r\n"), ("client0", ""));
        assert_eq!(request_parts("server lua local x = 1\nreturn x\r\n"), ("server", "lua local x = 1\nreturn x"));
    }

    #[test]
    fn readiness_fps_is_a_measured_number_or_absent() {
        assert_eq!(ready_fps("x=100.0 fps=3.25"), Some(3.25));
        assert_eq!(ready_fps("fps=0"), Some(0.0));
        for status in ["x=100.0", "fps=?", "fps=-1", "fps=NaN", "fps=inf", "fps=true"] {
            assert_eq!(ready_fps(status), None, "{status}");
        }
    }

    #[test]
    fn effective_display_and_agent_follow_actual_client_roles() {
        for (clients, no_display, single_player, display, agent) in [
            (0, false, false, false, false),
            (0, true, false, false, false),
            (1, false, false, true, false),
            (1, true, false, false, true),
            (1, false, true, true, true),
            (1, true, true, false, true),
        ] {
            let spec = Spec { clients, no_display, single_player, ..Spec::default() };
            spec.check().unwrap();
            assert_eq!(spec.has_client_display(), display, "{spec:?}");
            assert_eq!(spec.uses_agent(), agent, "{spec:?}");
            let with_dice = Spec { dice: Some(53), ..spec };
            assert_eq!(with_dice.check().is_ok(), agent, "{with_dice:?}");
        }
    }

    #[test]
    fn the_dice_come_from_the_worlds_seed_unless_given() {
        // FNV-1a over the seed's bytes, worked out by hand for "stagehand"; the same seed gives the same dice anywhere.
        let spec = Spec::default();
        assert_eq!(spec.dice_seed(), 8_350_989_633_451_404_264);
        assert_eq!(Spec { dice: Some(12345), ..Spec::default() }.dice_seed(), 12345);
        assert_ne!(Spec { seed: "other".into(), ..Spec::default() }.dice_seed(), spec.dice_seed());
    }

    #[test]
    fn a_gc_log_keeps_colons_spaces_and_literal_percent_in_the_filename() {
        let path = Path::new("evidence/2026-12-11T07:48:23+00:00 100% done/client0-gc.log");
        assert_eq!(
            gc_log_option(path).unwrap(),
            r#"-Xlog:gc:file="evidence/2026-12-11T07:48:23+00:00 100% done/client0-gc.log":uptime,time"#
        );
    }

    #[test]
    fn a_gc_log_refuses_filename_syntax_that_would_not_name_the_requested_file() {
        for token in ["\"", "%p", "%t", "%hn"] {
            let name = format!("evidence/no{token}substitution");
            let error = gc_log_option(Path::new(&name)).unwrap_err();
            assert!(error.downcast_ref::<Refused>().is_some(), "{error}");
            assert!(error.to_string().contains(&format!("{token:?}")), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_gc_log_argument_preserves_native_path_bytes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(OsStr::from_bytes(b"evidence/run \xff:12/client0-gc.log"));
        let option = gc_log_option(path).unwrap();
        assert_eq!(option.as_os_str().as_bytes(), b"-Xlog:gc:file=\"evidence/run \xff:12/client0-gc.log\":uptime,time");
    }

    #[test]
    fn a_game_gets_a_temporary_folder_of_its_own_in_its_cache() {
        let cache = tempfile::tempdir().unwrap();
        let option = private_tmp(cache.path()).unwrap();
        assert_eq!(option, format!("-Djava.io.tmpdir={}", cache.path().join("tmp").display()));
        assert!(cache.path().join("tmp").is_dir());
    }

    #[test]
    fn a_fatal_line_in_a_sides_own_output_is_kept_and_fails_the_session_as_the_configurations() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::create(&dir.path().join("events.jsonl")).unwrap();
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let out = dir.path().join("client0.log");
        // The agent speaks first, before the game's console exists (as it did in a live session).
        std::fs::write(
            &out,
            "STAGEHAND agent clock=fixed step_ns=16666666 rate=0.0 display=none\n\
             STAGEHAND agent refused zombie/Lua/LuaManager: java.lang.IllegalStateException: no method init()V\n",
        )
        .unwrap();
        early_fatal(&out, "client0", &log, &state);
        let line = state.0.lock().unwrap().fatal.get("client0").cloned().expect("kept");
        assert!(line.contains("agent refused zombie/Lua/LuaManager"), "{line}");
        assert!(fatal_error("client0", &line).downcast_ref::<Refused>().is_some());
        // The console's own give-up lines stay the machine's: a run may be tried again.
        assert!(fatal_error("client0", "Timed out waiting for the server").downcast_ref::<Refused>().is_none());
        // A console rolled over: the end of the output is read again for answers and fatal lines alike.
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        std::fs::write(&out, "LOG  : Lua f:9> [STAGEHAND] SOLO-FAILED the session's sandbox file did not load\n")
            .unwrap();
        rescue(&out, "client0", &log, &state);
        assert!(state.0.lock().unwrap().fatal.get("client0").is_some_and(|l| l.contains("SOLO-FAILED")));
    }

    #[test]
    fn a_clock_reply_is_not_confirmation_that_the_requested_speed_took_effect() {
        let stock = Ack {
            seq: 42,
            ok: true,
            verb: "clock".into(),
            result: "hour=7.000 multiplier=1.000 true=1.000 fps=10".into(),
            round_trip: Duration::from_millis(17),
        };
        let missed = finish_speed(stock.clone(), clock_reports_speed(&stock, 1000));
        assert!(!missed.ok, "a successful query is not a successful speed change");
        assert_eq!(missed.seq, stock.seq);
        assert_eq!(missed.round_trip, stock.round_trip);
        assert!(missed.result.contains("did not confirm"), "{missed:?}");
        assert!(missed.result.contains("true=1.000"), "keep the actual readback");

        for value in ["500", "1000", "2000"] {
            let reading = Ack { result: format!("multiplier=1000 true={value}"), ..stock.clone() };
            assert_eq!(finish_speed(reading.clone(), clock_reports_speed(&reading, 1000)), reading);
        }
        for result in ["true=499.999", "true=2000.001", "true=1000 true=1", "true=NaN", "true=inf", "multiplier=1000"] {
            let reading = Ack { result: result.into(), ..stock.clone() };
            assert!(!clock_reports_speed(&reading, 1000), "{reading:?}");
        }
        let failed = Ack { ok: false, result: "true=1000".into(), ..stock.clone() };
        assert!(!clock_reports_speed(&failed, 1000));
        let unrelated = Ack { verb: "other".into(), result: "true=1000".into(), ..stock };
        assert!(!clock_reports_speed(&unrelated, 1000));
    }

    #[test]
    fn an_idle_time_reads_as_it_is_set() {
        // A short idle time is never shown as "0 min".
        assert_eq!(span(8), "8 s");
        assert_eq!(span(20), "20 s");
        assert_eq!(span(119), "119 s");
        assert_eq!(span(120), "2 min");
        assert_eq!(span(1800), "30 min");
        assert_eq!(span(1830), "30 min 30 s");
    }

    #[test]
    fn an_idle_close_replaces_the_reason_whole_and_keeps_a_request_that_won_the_race() {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("control");
        std::fs::create_dir(&control).unwrap();
        let closed = control.join("closed");
        // Keep a second name for the old file. Writing in place would change it too, without a timing race in the test.
        let previous = dir.path().join("previous");
        std::fs::write(&previous, "previous reason").unwrap();
        std::fs::hard_link(&previous, &closed).unwrap();
        let why = "idle: another project is waiting";
        assert!(close_if_quiet(&control, why).unwrap());
        assert_eq!(std::fs::read_to_string(&previous).unwrap(), "previous reason");
        let err = request(dir.path(), "server", "ping", Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.to_string(), format!("the session has ended: {why}"));

        std::fs::remove_file(&closed).unwrap();
        let admission = control_admission(&control, Duration::ZERO).unwrap().unwrap();
        // The sender has the admission lock but has not published its request. The session must not say it closed.
        assert!(!close_if_quiet(&control, why).unwrap());
        assert!(!closed.exists());
        let waiting = control.join("already-here.req");
        std::fs::write(&waiting, "server ping").unwrap();
        drop(admission);
        assert!(!close_if_quiet(&control, why).unwrap());
        assert!(!closed.exists());
        assert_eq!(std::fs::read_to_string(&waiting).unwrap(), "server ping");
        std::fs::remove_file(&waiting).unwrap();
        assert!(close_if_quiet(&control, why).unwrap(), "the remaining lock file holds no one up");
    }

    #[test]
    fn a_request_to_a_closed_session_is_refused_at_once_not_left_to_time_out() {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("control");
        std::fs::create_dir_all(&control).unwrap();
        // Closed before it is sent: refused without being sent.
        crate::lua::write_whole(&control.join("closed"), "idle: no request for 30 min").unwrap();
        let err = request(dir.path(), "server", "ping", Duration::from_secs(30)).unwrap_err();
        assert!(err.to_string().contains("the session has ended: idle: no request for 30 min"), "{err}");
        // Simulate an older owner closing concurrently with an unclaimed request, using a complete marker.
        std::fs::remove_file(control.join("closed")).unwrap();
        let closing = control.clone();
        let closer = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while pending_requests(&closing).unwrap().is_empty() {
                assert!(Instant::now() < deadline, "the request was not published");
                std::thread::sleep(Duration::from_millis(5));
            }
            crate::lua::write_whole(&closing.join("closed"), "idle: x").unwrap();
        });
        let started = Instant::now();
        let err = request(dir.path(), "server", "ping", Duration::from_secs(30)).unwrap_err();
        closer.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(err.to_string().contains("the session has ended: idle: x"), "{err}");
        let left: Vec<_> = std::fs::read_dir(&control)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "req"))
            .collect();
        assert!(left.is_empty(), "the refused request was taken back");
    }

    #[test]
    fn a_claimed_or_previous_request_occupies_its_exact_submission_stem() {
        let dir = tempfile::tempdir().unwrap();
        let request = dir.path().join("one.req");
        let other = dir.path().join("two.req");
        assert!(require_unused_request_stem(&request).is_ok());
        for extension in ["req", "run", "restmp", "res"] {
            let artifact = request.with_extension(extension);
            std::fs::write(&artifact, "older evidence").unwrap();
            assert!(require_unused_request_stem(&request).unwrap_err().to_string().contains("was not sent"));
            assert!(require_unused_request_stem(&other).is_ok());
            assert_eq!(std::fs::read_to_string(&artifact).unwrap(), "older evidence");
            std::fs::remove_file(artifact).unwrap();
        }
    }

    #[test]
    fn busy_admission_discards_only_the_senders_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("control");
        std::fs::create_dir(&control).unwrap();
        let older = control.join("previous.reqtmp");
        std::fs::write(&older, "other sender").unwrap();
        let _admission = control_admission(&control, Duration::ZERO).unwrap().unwrap();
        let error = request(dir.path(), "server", "ping", Duration::from_millis(15)).unwrap_err();
        assert!(error.to_string().contains("admission is busy"), "{error}");
        assert_eq!(std::fs::read_to_string(&older).unwrap(), "other sender");
        let entries = std::fs::read_dir(control).unwrap().collect::<std::io::Result<Vec<_>>>().unwrap();
        assert_eq!(entries.len(), 2, "only admission.lock and the other sender's staging file remain");
    }

    #[test]
    fn an_exact_response_does_not_count_before_the_owner_claims_its_request() {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("control");
        std::fs::create_dir(&control).unwrap();
        let fake = control.clone();
        let writer = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                if let Some(path) = pending_requests(&fake).unwrap().first() {
                    write_answer(path, true, "unclaimed response");
                    return;
                }
                assert!(Instant::now() < deadline, "the request did not appear");
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let error = request(dir.path(), "server", "ping", Duration::from_millis(400)).unwrap_err();
        writer.join().unwrap();
        assert!(error.to_string().contains("it was never started"), "{error}");
        assert!(pending_requests(&control).unwrap().is_empty());
    }

    #[test]
    fn an_idle_session_looks_once_quiet_for_its_time_since_its_last_request_was_done() {
        let start = Instant::now();
        let mut watch = IdleWatch { idle: Duration::from_secs(60), quiet_since: start, looked: None };
        assert!(!watch.due(start + Duration::from_secs(59)));
        assert!(watch.due(start + Duration::from_secs(60)));
        assert!(!watch.due(start + Duration::from_secs(62)), "then every five seconds");
        assert!(watch.due(start + Duration::from_secs(65)));
        // A request that took 90 s and ended at 155 s starts the quiet anew.
        watch.busy(start + Duration::from_secs(155));
        assert!(!watch.due(start + Duration::from_secs(156)));
        assert!(watch.due(start + Duration::from_secs(215)));
    }

    #[test]
    fn idle_ack_ingest_archives_every_row_without_retaining_payloads() {
        const ROWS: u64 = 4096;
        const BYTES: usize = 1024;
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("events.jsonl");
        let log = EventLog::create(&path).unwrap();
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let text = "p".repeat(BYTES);
        for seq in 1..=ROWS {
            read_line("client0", &format!("[STAGEHAND] ACK {seq} ok probe {text}"), &log, &state);
        }
        assert_eq!(BufReader::new(File::open(path).unwrap()).lines().count(), ROWS as usize);
        let shared = state.0.lock().unwrap();
        let receipt = shared.active_ack.as_ref().and_then(|a| a.first.as_ref());
        let retained = usize::from(receipt.is_some());
        let bytes = receipt.map_or(0, |ack| ack.result.len());
        assert_eq!((retained, bytes), (0, 0), "no command was waiting");
    }

    #[test]
    fn acknowledgement_cutoff_and_receipt_order_are_monotonic() {
        // Use an expired timeline: the wait does not sleep, but a timely stamped reply is usable by a late waker.
        let start = Instant::now() - Duration::from_secs(4);
        let deadline = start + Duration::from_millis(60);
        let epsilon = Duration::from_millis(1);
        assert_eq!(ack_poll_cutoff(start, deadline), deadline);
        assert_eq!(ack_poll_cutoff(start, start + Duration::from_secs(2)), start + Duration::from_secs(1));
        assert_eq!(ack_poll_cutoff(deadline, deadline), deadline);

        for (observed, source, seq, verb, allowed) in [
            (start - epsilon, "server", 42, "probe", false),
            (start, "server", 42, "probe", true),
            (deadline, "server", 42, "probe", true),
            (deadline + epsilon, "server", 42, "probe", false),
            (start, "client0", 42, "probe", false),
            (start, "server", 43, "probe", false),
            (start, "server", 42, "wrong", false),
        ] {
            let active = ActiveAck {
                source: "server".into(),
                seq: 42,
                verb: "probe".into(),
                started: start,
                deadline,
                first: None,
            };
            let mut shared = Shared { active_ack: Some(active), ..Shared::default() };
            assert_eq!(
                shared.record_ack(
                    source,
                    seq,
                    ReceivedAck { ok: true, verb: verb.into(), result: "test".into() },
                    observed
                ),
                allowed
            );
            let state: State = Arc::new((Mutex::new(shared), Condvar::new()));
            let result = wait_until_at(&state, deadline, |s| Some(s.active_ack.as_ref()?.first.as_ref()?.ok));
            if allowed {
                assert!(result.unwrap(), "a timely answer was lost");
            } else {
                assert!(result.unwrap_err().is::<WaitExpired>(), "an uncorrelated reply settled the command");
            }
        }
    }

    #[test]
    fn only_the_first_active_ack_settles_even_when_rescued_before_waiting() {
        let work = tempfile::tempdir().unwrap();
        let events = work.path().join("events.jsonl");
        let log = EventLog::create(&events).unwrap();
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let raw = work.path().join("owner.log");
        let pending = work.path().join("owner.tmp");
        std::fs::write(
            &pending,
            "[STAGEHAND] ACK 42 fail probe first
[STAGEHAND] ACK 40 ok stale archive only
",
        )
        .unwrap();
        read_line("server", "[STAGEHAND] ACK 42 ok probe before dispatch", &log, &state);
        // Publish only a scratch input to the parser, not a command or a game mailbox.
        let waiting = std::thread::scope(|scope| {
            let (published, visible) = std::sync::mpsc::sync_channel(0);
            let (raw, log, state) = (&raw, &log, &state);
            let follow = scope.spawn(move || {
                visible.recv_timeout(Duration::from_secs(10)).unwrap();
                read_line("client0", "[STAGEHAND] ACK 42 ok probe wrong source", log, state);
                read_line("server", "[STAGEHAND] ACK 42 ok wrong wrong verb", log, state);
                rescue(raw, "server", log, state);
            });
            let waiting = AckWait::publish(state, "server".into(), 42, "probe", Duration::from_secs(10), || {
                std::fs::rename(&pending, raw)?;
                published.send(()).unwrap();
                Ok(())
            })
            .unwrap();
            follow.join().unwrap();
            waiting
        });
        read_line("server", "[STAGEHAND] ACK 42 ok wrong cannot overwrite", &log, &state);
        read_line("server", "[STAGEHAND] ACK 42 ok probe cannot upgrade", &log, &state);
        let ack = wait_until_at(&state, waiting.deadline, |s| s.active_ack.as_ref()?.first.clone()).unwrap();
        assert!(!ack.ok);
        assert_eq!(ack.result, "first");
        drop(waiting);
        rescue(&raw, "server", &log, &state);
        assert!(state.0.lock().unwrap().active_ack.is_none());
        let rows: Vec<Value> = BufReader::new(File::open(events).unwrap())
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        assert_eq!(rows.len(), 9);
        assert_eq!(rows.iter().filter(|r| r["rescued"] == true).count(), 4);
        assert_eq!(rows.iter().filter(|r| r["seq"] == 40 && r["result"] == "archive only").count(), 2);

        let refused = AckWait::publish(&state, "server".into(), 43, "probe", Duration::from_secs(10), || {
            std::fs::rename(&pending, &raw) // Already moved; the failing rename must not leave a slot.
        });
        assert!(refused.is_err());
        assert!(state.0.lock().unwrap().active_ack.is_none());
        let unanswered = AckWait::publish(&state, "server".into(), 44, "probe", Duration::ZERO, || Ok(())).unwrap();
        assert!(
            wait_until_at(&state, unanswered.deadline, |s| s.active_ack.as_ref()?.first.clone())
                .err()
                .unwrap()
                .is::<WaitExpired>()
        );
        drop(unanswered);
        assert!(state.0.lock().unwrap().active_ack.is_none());
    }

    #[test]
    fn a_predispatch_ack_delayed_behind_the_slot_mutex_cannot_settle_the_command() {
        let mut answered = Vec::new();
        for rescued in [false, true] {
            let work = tempfile::tempdir().unwrap();
            let events = work.path().join("events.jsonl");
            let log = EventLog::create(&events).unwrap();
            let raw = work.path().join("owner.log");
            let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
            let before = "[STAGEHAND] ACK 17 ok probe predispatch";
            std::fs::write(&raw, format!("{before}\n")).unwrap();

            // Let the receiver read and archive a line with the future tuple, but hold its correlation lock.
            // This only exercises Rust archive/wait state; there is no game, mailbox or command dispatch.
            let mut shared = state.0.lock().unwrap();
            std::thread::scope(|scope| {
                let reader = scope.spawn(|| {
                    if rescued {
                        rescue(&raw, "server", &log, &state);
                    } else {
                        read_line("server", before, &log, &state);
                    }
                });
                let limit = Instant::now() + Duration::from_secs(5);
                let archived = loop {
                    if std::fs::read(&events).unwrap().ends_with(b"\n") {
                        break true;
                    }
                    if Instant::now() >= limit {
                        break false;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };
                let started = Instant::now();
                shared.active_ack = Some(ActiveAck {
                    source: "server".into(),
                    seq: 17,
                    verb: "probe".into(),
                    started,
                    deadline: started + Duration::from_secs(5),
                    first: None,
                });
                drop(shared);
                reader.join().unwrap();
                assert!(archived, "early observation never reached the archive");
            });

            read_line("server", "[STAGEHAND] ACK 17 ok probe in-window", &log, &state);
            let shared = state.0.lock().unwrap();
            let active = shared.active_ack.as_ref().unwrap();
            answered.push((rescued, active.first.as_ref().map(|ack| ack.result.clone())));

            let rows: Vec<Value> = BufReader::new(File::open(&events).unwrap())
                .lines()
                .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
                .collect();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["result"], "predispatch");
            assert_eq!(rows[0]["rescued"].as_bool(), rescued.then_some(true));
            assert_eq!(rows[1]["result"], "in-window");
        }
        assert_eq!(answered, [(false, Some("in-window".into())), (true, Some("in-window".into()))]);
    }

    #[test]
    fn agent_pixel_fallback_fixture_counterfeits_and_exception_payload_are_not_promoted() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let log = EventLog::create(&events).unwrap();
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        read_line("client0", "LOG> [STAGEHAND] EV agent-pixel-fallback observed=true", &log, &state);
        read_line("client0", "LOG> [STAGEHAND] OBS 9 2 5.0 agent-pixel-fallback observed=true", &log, &state);
        let exact = "STAGEHAND agent kept the pixels of zombie/core/Drawable$Part: java.lang.IllegalStateException: quoted STAGEHAND agent refused text";
        read_line("client0", exact, &log, &state);
        note_fatal("client0", exact, &log, &state);
        let raw = dir.path().join("client0.log");
        std::fs::write(&raw, format!("{exact} [STAGEHAND] ACK 9 ok unrelated mock\n")).unwrap();
        rescue(&raw, "client0", &log, &state);
        assert_eq!(std::fs::read_to_string(events).unwrap(), "");
        let s = state.0.lock().unwrap();
        assert!(s.fatal.is_empty() && s.active_ack.is_none());
        drop(s);

        // Keep genuine failures that follow a diagnostic quoting the same words.
        let refused = "STAGEHAND agent refused zombie/core/Drawable: shape drift; the fixed clock is off";
        std::fs::write(&raw, format!("{exact}\n{refused}\n")).unwrap();
        for receive in [early_fatal, rescue] {
            let fresh: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
            receive(&raw, "client0", &log, &fresh);
            assert_eq!(fresh.0.lock().unwrap().fatal["client0"], refused);
        }
    }

    #[test]
    fn owned_headless_agent_pixel_fallback_is_late_nonfatal_bounded_and_flagged_once() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let log = Arc::new(EventLog::create(&events).unwrap());
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let (mut owned, mut out, _) = OwnerOutput::client(dir.path().join("client0.log"), true).unwrap();
        read_line("client0", "LOG> [STAGEHAND] READY fps=60", &log, &state);
        read_line(
            "client0",
            "LOG> [STAGEHAND] EV clock-sample seq=9 wall_clock=fixed-monotonic wall_s=1.0 world_s=30.0 \
             world_s_per_wall_s=30.0 world_step_max_s=0.5 physics_step_max_s=0.016667 multiplied_step_max_s=0.016667 \
             updates=60 fixed_frames=60 fixed_step_s=0.016666666",
            &log,
            &state,
        );
        let normal = std::fs::read_to_string(&events).unwrap();
        assert!(normal.contains(r#""kind":"clock-sample""#));

        let exact = b"STAGEHAND agent kept the pixels of zombie/core/Drawable$Part: java.lang.IllegalStateException: private detail";
        out.write_all(b"LOG> ").unwrap();
        out.write_all(exact).unwrap();
        out.write_all(b"\nSTAGEHAND agent kept the pixels of zombie/core//Drawable: bad\n").unwrap();
        owned.note_pixels("client0", &log);
        assert_eq!(std::fs::read_to_string(&events).unwrap(), normal);

        out.write_all(&exact[..33]).unwrap();
        owned.note_pixels("client0", &log);
        out.write_all(&exact[33..]).unwrap();
        out.write_all(&vec![b'x'; 70 * 1024]).unwrap();
        owned.note_pixels("client0", &log);
        assert_eq!(std::fs::read_to_string(&events).unwrap(), normal);
        assert_eq!(owned.pixels.as_ref().unwrap().head.len(), AGENT_PIXEL_HEAD);

        out.write_all(b"\r\n").unwrap();
        out.write_all(exact).unwrap();
        out.write_all(b"\n").unwrap();
        let console = dir.path().join("console.txt");
        // This test isolates the JVM advisory; the independent raw game console is present but empty.
        std::fs::write(&console, b"").unwrap();
        follow(
            console,
            dir.path().join("client0-full.log"),
            owned,
            "client0".into(),
            log,
            state.clone(),
            Arc::new(AtomicBool::new(true)),
        );
        let reported = std::fs::read_to_string(events).unwrap();
        assert!(!reported.contains("private detail") && !reported.contains("Drawable"));
        let found: Vec<Value> =
            reported.strip_prefix(&normal).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["source"], "client0");
        assert_eq!(found[0]["kind"], AGENT_PIXEL_FALLBACK);
        assert_eq!(found[0]["observed"], true);
        assert_eq!(found[0]["plane"], "owner-jvm-output");
        let s = state.0.lock().unwrap();
        assert_eq!(s.ready["client0"], Some(60.0));
        assert!(s.fatal.is_empty() && s.stopped.is_none());
    }

    #[test]
    fn owner_pixel_fallback_excludes_a_prior_attempt_replacement_and_display_client() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let log = EventLog::create(&events).unwrap();
        let path = dir.path().join("client0.log");
        let line = b"STAGEHAND agent kept the pixels of zombie/core/Drawable: java.lang.IllegalStateException\n";
        std::fs::write(&path, line).unwrap();
        assert!(
            matches!(OwnerOutput::client(path.clone(), true), Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists)
        );
        std::fs::rename(&path, dir.path().join("previous-attempt.log")).unwrap();

        let (mut current, mut out, _) = OwnerOutput::client(path.clone(), true).unwrap();
        std::fs::rename(&path, dir.path().join("current-open.log")).unwrap();
        std::fs::write(&path, line).unwrap();
        current.note_pixels("client0", &log);
        let (mut display, mut out_display, _) = OwnerOutput::client(dir.path().join("client1.log"), false).unwrap();
        out_display.write_all(line).unwrap();
        display.note_pixels("client1", &log);
        assert_eq!(std::fs::read_to_string(&events).unwrap(), "");

        out.write_all(line).unwrap();
        current.note_pixels("client0", &log);
        out.write_all(line).unwrap();
        current.note_pixels("client0", &log);
        let receipt: Value = serde_json::from_str(&std::fs::read_to_string(events).unwrap()).unwrap();
        assert_eq!(receipt["kind"], AGENT_PIXEL_FALLBACK);
        assert_eq!(receipt["source"], "client0");
    }

    #[test]
    fn the_games_own_give_up_while_loading_is_fatal_and_an_answer_is_heard() {
        let dir = std::env::temp_dir().join(format!("stagehand-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = EventLog::create(&dir.join("events.jsonl")).unwrap();
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        // As selftest-6's client wrote them.
        read_line("client0", "LOG  : General      f:0 st:0> Waiting for the server to send player data", &log, &state);
        assert!(state.0.lock().unwrap().fatal.is_empty());
        read_line("client0", "ERROR: General      f:0 st:0> GameLoadingState$1.run> Exception thrown", &log, &state);
        let _waiting =
            AckWait::publish(&state, "server".into(), 42, "ping", Duration::from_secs(10), || Ok(())).unwrap();
        read_line("server", "LOG  : Lua          f:1 st:5> [STAGEHAND] ACK 42 ok ping pong server", &log, &state);
        let s = state.0.lock().unwrap();
        assert!(s.fatal["client0"].contains("GameLoadingState$1.run> Exception thrown"));
        let ack = s.active_ack.as_ref().unwrap().first.as_ref().unwrap();
        assert!(ack.ok);
        assert_eq!((ack.verb.as_str(), ack.result.as_str()), ("ping", "pong server"));
        drop(s);
        let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(events.contains(r#""kind":"fatal""#) && events.contains(r#""kind":"ack""#), "{events}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
