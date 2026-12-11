//! `stagehand`: the shared Project Zomboid lab's command.

mod lockstep_report;
mod replay;
mod tune;

use anyhow::Result;
use clap::{Parser, Subcommand};
use stagehand::machine::{self, Config, Limits, Outcome, Wait, guard, lock, memory};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The exit code of a run the machine had no room for, or that its guard stopped: not the run's own failure, so a
/// script may try it again later (sysexits' EX_TEMPFAIL).
const TEMPFAIL: i32 = 75;

#[derive(Parser)]
#[command(name = "stagehand", version, about = "The shared Project Zomboid lab")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a command under the machine's limits: a heavy slot of the machine-wide lock (with every extra lock file
    /// configured), enough memory to start, the configured CPUs and priority, and the memory guards while it runs.
    /// Exits with the command's own status, or 75 when it did not run or the guard stopped it.
    Hold {
        /// Hold the run to this named profile of the machine's configuration (`[profiles.<name>]`) instead of the
        /// machine's own limits.
        #[arg(long)]
        profile: Option<String>,
        /// A light run: no heavy slot and no start gate, only the CPUs, the priority and the guards (a build, say).
        #[arg(long)]
        light: bool,
        /// Fail at once (75, NOT RUN) instead of waiting for a slot or for memory.
        #[arg(long, conflicts_with = "wait_max")]
        no_wait: bool,
        /// Wait at most this many seconds for a slot and memory.
        #[arg(long)]
        wait_max: Option<u64>,
        /// Stop the run if it is still going after this many seconds.
        #[arg(long)]
        deadline: Option<u64>,
        /// GiB the run takes itself as it gets going (a game pair's heaps, say): it starts only with that much above
        /// the stop line too, so the guard does not stop it as it grows.
        #[arg(long, conflicts_with = "light")]
        needs_gib: Option<f64>,
        /// The command and its arguments.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Show the machine's limits, its memory now, how firmly limits can be held, and who holds the lock.
    Status {
        /// Show the limits as this profile sets them.
        #[arg(long)]
        profile: Option<String>,
    },
    /// Pause a project's heavy runs: those waiting keep their place in line but are passed over, and new ones wait,
    /// until `stagehand resume`. Its running runs go on.
    Pause {
        /// A folder of the project (by default the current one); every worktree of a repository is one project.
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Let a paused project's heavy runs go again.
    Resume {
        /// A folder of the project (by default the current one).
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Build a mod's Workshop package from its stagehand.toml: only what the allowlist says it ships, zipped the same
    /// way every time, with manifest.json listing every file's SHA-256.
    Package {
        /// The project's root (the folder with stagehand.toml).
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Lint a mod's Lua with selene (linked in) under the project's selene.toml, reading Lua 5.1 only. Exits 1 on any
    /// error.
    Lint {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Files or folders (default: the mod folder stagehand.toml names).
        paths: Vec<PathBuf>,
    },
    /// Format a mod's Lua with StyLua (linked in) under the project's stylua.toml. With --check, change nothing and
    /// exit 1 if any file is not formatted.
    Fmt {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        check: bool,
        paths: Vec<PathBuf>,
    },
    /// Generate selene's standard library for the game from the installed game (no JVM): the classes it exposes to
    /// Lua, its global functions, the globals its own Lua defines and the mod's own. Use it as `std = "lua51+pz"`.
    Std {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        game: Option<PathBuf>,
        /// Where to write it (default: pz.yml in the project's root).
        #[arg(long)]
        out: Option<PathBuf>,
        /// The mod's Lua (default: the mod folder stagehand.toml names).
        paths: Vec<PathBuf>,
    },
    /// Generate the measured Lua module from the configured session evidence folders.
    Calibrate {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Verify the shipped module against its source runs without writing.
        #[arg(long)]
        check: bool,
    },
    /// Judge each configured run against the others, or one fresh run against all of them, kind by kind.
    Conform {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// A separate evidence folder relative to the project root. Default: leave each configured run out in turn.
        #[arg(long)]
        holdout: Option<PathBuf>,
    },
    /// Read the game facts `[facts]` in stagehand.toml names from the installed game (no JVM): write the values into
    /// the generated Lua module. File values and method literals require a fingerprints path in [facts]. When watched code is not
    /// as recorded (changed, or new), name it and write nothing; --accept-engine takes the new fingerprints. Exits 0
    /// when done, 1 when code changed or is gone (or, with --check, a file is not what the game gives), 75 with no
    /// install.
    Facts {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        game: Option<PathBuf>,
        /// Write nothing; fail when the module or the fingerprints are not what the game and stagehand.toml give now.
        #[arg(long, conflicts_with = "accept")]
        check: bool,
        /// Write the fingerprints of watched code that changed or is new, once it is read and what each one's note
        /// names is mended.
        #[arg(long = "accept-engine")]
        accept: bool,
    },
    /// Find the installed game and show what the lab would launch.
    Game {
        /// The folder holding projectzomboid.jar (default: $PZ_GAME_DIR, then the Steam libraries).
        #[arg(long)]
        game: Option<PathBuf>,
    },
    /// Start a disposable loopback session (the game's own server and headless clients, with the lab's fixture and
    /// the mods named) and keep it until `stagehand stop`, Ctrl-C or the machine's guard ends it.
    Session {
        #[command(flatten)]
        session: SessionArgs,
        /// Enable on-demand XWD artifacts from the lab’s own private Xvfb clients.
        #[arg(long)]
        screenshots: bool,
    },
    /// Send one command to a running session: `server <verb> ...`, `client<N> <verb> ...`, `console <admin command>`,
    /// or `lab speed <N>`, `lab status` or `lab screenshot client<N>` (opt-in sessions). Everything after the target is
    /// the command (it may run over several lines,
    /// such as a chunk for `lua`), so send's own options go before the target. Prints its answer; exits 1 if the answer
    /// is a failure.
    Send {
        #[arg(long)]
        evidence: PathBuf,
        target: String,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        line: Vec<String>,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    /// Stop a running session: through its owner, or (where the owner is gone) the processes it recorded.
    Stop {
        #[arg(long)]
        evidence: PathBuf,
    },
    /// Read a session's event log: every command and answer, the fixtures' events, the guard's decisions.
    Log {
        #[arg(long)]
        evidence: PathBuf,
        /// Only these kinds (ack, send, beat, error, guard-stop, ...).
        #[arg(long)]
        kind: Vec<String>,
        /// Only from this source (lab, server, client0, ...).
        #[arg(long)]
        source: Option<String>,
        /// Keep following the log as the session writes it.
        #[arg(long)]
        follow: bool,
        /// Print the events as JSON lines.
        #[arg(long)]
        json: bool,
    },
    /// Play scenario files (TOML steps) in one fresh session and write report.json and report.md beside its log.
    Scenario {
        #[command(flatten)]
        session: SessionArgs,
        /// Require a fixed tick and fail if the finished client's logs record a worker bypass.
        #[arg(long)]
        require_lockstep: bool,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Play the lab's own scenario with at least one client, including the clock at 1000x and the render levels.
    Selftest {
        #[command(flatten)]
        session: SessionArgs,
    },
    /// Play the mod's hermetic simulation (`[sim]` in stagehand.toml) in kahlua-rs: every scenario round by round in
    /// worker threads, each round reseeded, judged against the baseline file's record. Writes sim.json, report.json and
    /// report.md. Exits 0 when every check passed, 1 when one failed, 75 when it did not run or the guard stopped it.
    Sim {
        #[command(flatten)]
        sim: SimArgs,
    },
    /// Search the mod's declared decision constants on paired seeded rounds and validate on unseen rounds.
    Tune(tune::Args),
    /// Replay a session's fixture snapshots in the mod's hermetic simulation.
    Replay(replay::Args),
    /// The child process `sim` starts under the machine's guard (not for use by hand).
    #[command(hide = true)]
    SimWorker {
        #[arg(long)]
        spec: PathBuf,
    },
    /// Run the mod's test files (`[unit]` in stagehand.toml) in kahlua-rs, each in a fresh state with Lua 5.1's
    /// `package` and a `require` that honours it. A file passes when it ends without raising (and its output holds the
    /// pass pattern and no fail pattern, where the project sets them). Exits 0 when every file passed, 1 when one
    /// failed, 75 when it did not run or the guard stopped it.
    Unit {
        #[command(flatten)]
        unit: UnitArgs,
    },
    /// The child process `unit` starts under the machine's guard (not for use by hand).
    #[command(hide = true)]
    UnitWorker {
        #[arg(long)]
        spec: PathBuf,
    },
}

#[derive(clap::Args)]
struct UnitArgs {
    /// The project's root (the folder with stagehand.toml).
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// The run's evidence folder (it must not exist yet; default: .lab/unit-<time> in the root).
    #[arg(long)]
    evidence: Option<PathBuf>,
    /// Only the files whose path holds this text.
    #[arg(long)]
    only: Option<String>,
    /// Worker threads (default: one per core the machine's configuration gives the lab).
    #[arg(long)]
    workers: Option<usize>,
    /// The folder holding the game, for the pz environment (default: $PZ_GAME_DIR, then the Steam libraries).
    #[arg(long)]
    game: Option<PathBuf>,
    /// Stop a file still running after this many seconds (default: stagehand.toml's, else 180).
    #[arg(long)]
    timeout: Option<u64>,
    /// Stop a file after this many VM instructions.
    #[arg(long)]
    instructions: Option<u64>,
    /// Hold the run to this profile of the machine's configuration.
    #[arg(long)]
    profile: Option<String>,
    /// Stop the whole run if it is still going after this many seconds.
    #[arg(long)]
    deadline: Option<u64>,
    /// A value for every file's ARGS, after stagehand.toml's own; repeat for more.
    #[arg(long = "arg", allow_hyphen_values = true)]
    args: Vec<String>,
    /// These test files instead of the ones stagehand.toml's globs name.
    files: Vec<PathBuf>,
}

#[derive(clap::Args)]
struct SimArgs {
    /// The project's root (the folder with stagehand.toml).
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// The run's evidence folder (it must not exist yet; default: .lab/sim-<time> in the root).
    #[arg(long)]
    evidence: Option<PathBuf>,
    /// Only the scenarios whose name holds this text.
    #[arg(long)]
    only: Option<String>,
    /// Rounds per scenario (default: the baseline's). Any other than the baseline's, or a --first, --seed or --set,
    /// makes a run in which every round must pass, instead of one held to the record.
    #[arg(long)]
    rounds: Option<u64>,
    /// The first round (default 0).
    #[arg(long)]
    first: Option<u64>,
    /// Search the N rounds past the recorded ones for rounds the mod loses (with --record, keep them in the baseline,
    /// where every plain run then plays them).
    #[arg(long, conflicts_with_all = ["rounds", "first"])]
    hunt: Option<u64>,
    /// The run's seed (default: stagehand.toml's).
    #[arg(long)]
    seed: Option<u32>,
    /// A setting handed to the module's `play` in its third argument, KEY=VALUE; repeat for more.
    #[arg(long = "set")]
    set: Vec<String>,
    /// Write what the run measured into the baseline file.
    #[arg(long)]
    record: bool,
    /// Another run's sim.json (or its evidence folder): every round both played must have the same outcome,
    /// fingerprint and metrics.
    #[arg(long)]
    compare: Option<PathBuf>,
    /// Worker threads (default: one per core the machine's configuration gives the lab).
    #[arg(long)]
    workers: Option<usize>,
    /// The folder holding projectzomboid.jar, for the pz environment (default: $PZ_GAME_DIR, then the Steam libraries).
    #[arg(long)]
    game: Option<PathBuf>,
    /// Stop a worker after this many VM instructions.
    #[arg(long)]
    instructions: Option<u64>,
    /// Hold the run to this profile of the machine's configuration.
    #[arg(long)]
    profile: Option<String>,
    /// Fail at once (75, NOT RUN) instead of waiting for a heavy slot and memory.
    #[arg(long, conflicts_with = "wait_max")]
    no_wait: bool,
    /// Wait at most this many seconds for a heavy slot and memory.
    #[arg(long)]
    wait_max: Option<u64>,
    /// Stop the run if it is still going after this many seconds.
    #[arg(long)]
    deadline: Option<u64>,
}

#[derive(clap::Args)]
struct SessionArgs {
    /// The session's evidence folder (it must not exist yet; keep it under .lab/).
    #[arg(long)]
    evidence: PathBuf,
    /// The folder holding projectzomboid.jar (default: $PZ_GAME_DIR, then the Steam libraries).
    #[arg(long)]
    game: Option<PathBuf>,
    /// A mod under test (a folder with 42/mod.info); repeat for more.
    #[arg(long = "mod")]
    mods: Vec<PathBuf>,
    /// Number of clients (default: the roster length, or one legacy admin). Use 0 with `session` or a server-only `scenario` for a display-free server.
    #[arg(long)]
    clients: Option<u32>,
    /// Read the default roster from [session] in this project's stagehand.toml.
    #[arg(long)]
    root: Option<PathBuf>,
    /// One client in index order, ROLE:USERNAME (or ROLE for labplayerN). Repeat for the full roster.
    #[arg(long = "client", value_name = "ROLE[:USERNAME]", value_parser = parse_client)]
    roster: Vec<stagehand::session::Client>,
    /// Hold the session to this profile of the machine's configuration.
    #[arg(long)]
    profile: Option<String>,
    /// Fail at once (75, NOT RUN) instead of waiting for a heavy slot and memory.
    #[arg(long, conflicts_with = "wait_max")]
    no_wait: bool,
    /// Wait at most this many seconds for a heavy slot and memory.
    #[arg(long)]
    wait_max: Option<u64>,
    /// The clients' window, WIDTHxHEIGHT (it may be smaller than the game's options allow).
    #[arg(long, default_value = "800x600")]
    window: String,
    /// Draw the clients with Mesa's software renderer on the lab's own cores.
    #[arg(long)]
    software_gl: bool,
    /// Start the clients with the game's -debug flag.
    #[arg(long)]
    debug: bool,
    /// One single-player game and no server: its one client is the world (send its commands to client0).
    #[arg(long, conflicts_with_all = ["roster", "server_ini"])]
    single_player: bool,
    /// Where a single-player world's player starts: X,Y,Z on the vanilla map, or MAP:X,Y,Z.
    #[arg(long, requires = "single_player", value_parser = parse_start)]
    start: Option<stagehand::session::Start>,
    /// Start the clients with no display at all: GLFW's null platform and software OpenGL (OSMesa), through the lab's
    /// agent, with no X server and no input tool.
    #[arg(long)]
    no_display: bool,
    /// How the game's frames take their step: `wall` (the game's own way), or a fixed tick of 1/60 s a frame at `max`
    /// speed or N game seconds per wall second (single-player only: in multiplayer the server owns the clock).
    #[arg(long, default_value = "wall", value_parser = parse_tick)]
    tick: stagehand::session::Tick,
    /// The world's generation seed.
    #[arg(long, default_value = "stagehand")]
    seed: String,
    /// The seed of the game's chance in a game the lab's agent runs (single-player, --no-display or a fixed tick): the
    /// same seed plays out the same way. Default: made from --seed.
    #[arg(long)]
    dice: Option<u64>,
    /// A server setting laid over the lab's, KEY=VALUE; repeat for more.
    #[arg(long = "server-ini")]
    server_ini: Vec<String>,
    /// The world's sandbox settings, as a SandboxVars file (default: a quiet world with no zombies of its own).
    #[arg(long)]
    sandbox: Option<PathBuf>,
    /// The server's JVM heap, in MiB.
    #[arg(long, default_value_t = 3072)]
    server_heap: u32,
    /// Each client's JVM heap, in MiB.
    #[arg(long, default_value_t = 4096)]
    client_heap: u32,
    /// How many times `scenario` and `selftest` try to start a session that did not come up (a busy machine can make
    /// the game give up loading). Files from a failed start go in a fresh `<evidence>.failed-<n>` folder.
    #[arg(long, default_value_t = 2)]
    attempts: u32,
}

fn main() {
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(code) => code,
        Err(e) if e.is::<stagehand::session::Interrupted>() => {
            eprintln!("stagehand: STOPPED ({e:#})");
            130
        }
        Err(e) => {
            eprintln!("stagehand: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run(cli: Cli) -> Result<i32> {
    match cli.command {
        Cmd::Hold { profile, light, no_wait, wait_max, deadline, needs_gib, command } => {
            hold(profile.as_deref(), light, no_wait, wait_max, deadline, needs_gib, &command)
        }
        Cmd::Status { profile } => status(profile.as_deref()),
        Cmd::Pause { project } => {
            let project = project_named(project)?;
            lock::pause(&project)?;
            println!(
                "paused {}: its waiting heavy runs keep their place but let others go first, until `stagehand resume`",
                project.name
            );
            Ok(0)
        }
        Cmd::Resume { project } => {
            let project = project_named(project)?;
            if lock::resume(&project)? {
                println!("resumed {}", project.name);
            } else {
                println!("{} was not paused", project.name);
            }
            Ok(0)
        }
        Cmd::Session { session, screenshots } => {
            let mut spec = session_spec(&session, &[])?;
            spec.screenshots = screenshots;
            spec.check()?;
            let mut evidence = stagehand::session::Evidence::new(&session.evidence)?;
            let mut s = match start_session(&session, &spec, &mut evidence)? {
                Ok(s) => s,
                Err(code) => return Ok(code),
            };
            eprintln!(
                "stagehand: session ready in {}; `stagehand send --evidence {} ...`",
                s.dir.display(),
                s.dir.display()
            );
            show_client_readiness(&s);
            let served = s.serve()?;
            if served.stopped {
                eprintln!("stagehand: STOPPED ({})", served.why);
                Ok(TEMPFAIL)
            } else {
                eprintln!("stagehand: session ending ({})", served.why);
                Ok(0)
            }
        }
        Cmd::Send { evidence, target, line, timeout } => {
            // Everything after the target is the command, so an option of send's own written there would reach the
            // fixture as part of it.
            if let Some(word) = line.iter().find(|w| {
                ["--evidence", "--timeout"].iter().any(|o| w.as_str() == *o || w.starts_with(&format!("{o}=")))
            }) {
                anyhow::bail!(
                    "`{word}` after the target would be sent as part of the command: put send's options before the \
                     target (stagehand send --evidence E --timeout 60 {target} ...)"
                );
            }
            let (ok, result) =
                stagehand::session::request(&evidence, &target, &line.join(" "), Duration::from_secs(timeout))?;
            println!("{} {result}", if ok { "ok" } else { "fail" });
            Ok(if ok { 0 } else { 1 })
        }
        Cmd::Stop { evidence } => {
            let recorded: Option<serde_json::Value> =
                std::fs::read_to_string(evidence.join("session.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
            let owner =
                recorded.as_ref().and_then(|v| Some((v["owner_pid"].as_u64()? as u32, v["owner_start"].as_u64()?)));
            if let Some((pid, start)) = owner.filter(|&(pid, start)| guard::process_is_live(pid, start)) {
                // Through the owner, which stops its processes the gentle way; it may be busy with a command first.
                let (ok, answer) = stagehand::session::request(&evidence, "lab", "stop", Duration::from_secs(300))?;
                anyhow::ensure!(ok, "the session refused to stop: {answer}");
                wait_for_owner_exit(pid, start, Duration::from_secs(180))?;
                println!("stopped");
            } else {
                let pids = stagehand::session::stop_recorded(&evidence)?;
                println!("stopped {} recorded processes", pids.len());
            }
            Ok(0)
        }
        Cmd::Log { evidence, kind, source, follow, json } => log(&evidence, &kind, source.as_deref(), follow, json),
        Cmd::Scenario { session, require_lockstep, files } => {
            let scenarios = files.iter().map(|f| stagehand::scenario::Scenario::read(f)).collect::<Result<Vec<_>>>()?;
            play(&session, &scenarios, require_lockstep)
        }
        Cmd::Selftest { session } => play(&session, &[stagehand::scenario::selftest()], false),
        Cmd::Tune(args) => tune::run(args),
        Cmd::Sim { sim: args } => sim(&args),
        Cmd::Replay(args) => replay::run(args),
        Cmd::SimWorker { spec } => {
            let spec = stagehand::sim::worker::WorkerSpec::read(&spec)?;
            Ok(if stagehand::sim::worker::work(&spec)? { 0 } else { 1 })
        }
        Cmd::Unit { unit: args } => unit(&args),
        Cmd::UnitWorker { spec } => {
            let spec = stagehand::unit::worker::UnitSpec::read(&spec)?;
            Ok(if stagehand::unit::worker::work(&spec)? { 0 } else { 1 })
        }
        Cmd::Package { root } => {
            let m = stagehand::package::build(&root)?;
            println!("package: {} ({} files) sha256 {}", m.zip, m.files.len(), m.zip_sha256);
            Ok(0)
        }
        Cmd::Lint { root, paths } => {
            let files = stagehand::check::lua_files(&root, &paths)?;
            let findings = stagehand::check::lint(&root, &files)?;
            for f in &findings {
                println!("{f}");
            }
            let errors = findings.iter().filter(|f| f.error).count();
            println!("lint: {} file(s), {errors} error(s), {} warning(s)", files.len(), findings.len() - errors);
            Ok(if errors > 0 { 1 } else { 0 })
        }
        Cmd::Fmt { root, check, paths } => {
            let files = stagehand::check::lua_files(&root, &paths)?;
            let changed = stagehand::check::format(&root, &files, check)?;
            for f in &changed {
                println!("{}{}", if check { "not formatted: " } else { "formatted: " }, f.display());
            }
            println!(
                "fmt: {} file(s), {} {}",
                files.len(),
                changed.len(),
                if check { "not formatted" } else { "rewritten" }
            );
            Ok(if check && !changed.is_empty() { 1 } else { 0 })
        }
        Cmd::Std { root, game, out, paths } => {
            let game = stagehand::game::find(game.as_deref())?;
            let files = stagehand::check::lua_files(&root, &paths)?;
            let lib = stagehand::std_gen::generate(&game, &files)?;
            let out = out.unwrap_or_else(|| root.join("pz.yml"));
            std::fs::write(&out, &lib.yaml)?;
            println!(
                "std: {} exposed classes, {} global functions, {} globals of the game's Lua, {} of the mod's -> {}",
                lib.exposed.len(),
                lib.functions.len(),
                lib.game_lua.len(),
                lib.mod_lua.len(),
                out.display()
            );
            Ok(0)
        }
        Cmd::Calibrate { root, check } => {
            let calibration = stagehand::calibrate::Calibration::read(&root)?;
            for line in calibration.generate(&root, check)? {
                eprintln!("stagehand: {line}");
            }
            println!("{} {}", if check { "verified" } else { "generated" }, calibration.module.display());
            if !check || calibration.aside.is_some() {
                eprintln!("stagehand: all excluded readings in {}", calibration.aside_report().display());
            }
            Ok(0)
        }
        Cmd::Conform { root, holdout } => {
            let calibration = stagehand::calibrate::Calibration::read(&root)?;
            use stagehand::calibrate::{SamplingUnit, Verdict};
            let rows = calibration.conform(&root, holdout.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&rows)?);
            let count = |v: Verdict| rows.iter().filter(|row| row.verdict == v).count();
            let decided = count(Verdict::Consistent) + count(Verdict::Outside);
            eprintln!(
                "stagehand: conform: {} consistent, {} outside, {} undecided, {} without a prediction, {} not observed",
                count(Verdict::Consistent),
                count(Verdict::Outside),
                count(Verdict::Undecided),
                count(Verdict::NoPrediction),
                count(Verdict::NoObservation)
            );
            if decided == 0 {
                let too_few =
                    |unit| rows.iter().any(|row| row.sampling == Some(unit) && row.verdict == Verdict::Undecided);
                let reason = match (too_few(SamplingUnit::Run), too_few(SamplingUnit::Reading)) {
                    (true, true) => "too few sessions and too few readings",
                    (true, false) if holdout.is_some() => {
                        "too few sessions: a session rank needs hundreds of sessions to reach the threshold"
                    }
                    (true, false) => {
                        "too few sessions. With leave-one-out, session ranks cannot reach the shared threshold"
                    }
                    (false, true) => "too few readings for the tests to resolve the threshold",
                    (false, false) => "no usable training readings or observations",
                };
                eprintln!("stagehand: conform: no row could be decided ({reason})");
            }
            Ok(i32::from(decided == 0 || rows.iter().any(|row| row.fails())))
        }
        Cmd::Facts { root, game, check, accept } => {
            use stagehand::facts::{Ended, Options};
            Ok(match stagehand::facts::run(&Options { root, game, check, accept })? {
                Ended::Done(lines) => {
                    lines.iter().for_each(|l| println!("{l}"));
                    0
                }
                Ended::Differs(lines) => {
                    lines.iter().for_each(|l| eprintln!("stagehand: facts: {l}"));
                    1
                }
                Ended::NotRun(why) => {
                    eprintln!("stagehand: NOT RUN ({why})");
                    TEMPFAIL
                }
            })
        }
        Cmd::Game { game } => {
            let game = stagehand::game::find(game.as_deref())?;
            println!("game: {}", stagehand::display_path(&game.dir));
            println!("jar: {}", stagehand::display_path(&game.jar));
            println!("java: {}", stagehand::display_path(&game.java));
            Ok(0)
        }
    }
}

fn wait_for_owner_exit(pid: u32, start: u64, timeout: Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    while guard::process_is_live(pid, start) {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        anyhow::ensure!(
            !left.is_zero(),
            "session owner pid {pid} is still running {} s after accepting the stop request",
            timeout.as_secs()
        );
        std::thread::sleep(left.min(Duration::from_millis(250)));
    }
    Ok(())
}

fn hold(
    profile: Option<&str>,
    light: bool,
    no_wait: bool,
    wait_max: Option<u64>,
    deadline: Option<u64>,
    needs_gib: Option<f64>,
    command: &[String],
) -> Result<i32> {
    if let Some(need) = needs_gib {
        anyhow::ensure!(need.is_finite() && need >= 0.0, "--needs-gib is a number of GiB, 0 or more");
    }
    let (config, _) = Config::load()?;
    let config = match profile {
        Some(name) => config.with_profile(name)?,
        None => config,
    };
    guard::catch_interrupts();
    let held = if light {
        None
    } else {
        let wait = if no_wait {
            Wait::No
        } else if let Some(s) = wait_max {
            Wait::Up(Duration::from_secs(s))
        } else {
            Wait::from_config(&config)
        };
        let need = needs_gib.unwrap_or(0.0);
        // Others see a waiting or holding run by its program alone.
        let label = std::path::Path::new(&command[0])
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| command[0].clone());
        match machine::start_heavy_needing(&config, &label, need, wait, |note| eprintln!("stagehand: {note}"))? {
            Ok(held) => Some(held),
            Err(not_run) => {
                eprintln!("stagehand: NOT RUN ({not_run})");
                return Ok(TEMPFAIL);
            }
        }
    };
    // A heavy run is held to the limits it was admitted by, a light one to those of now.
    let limits = match &held {
        Some(held) => Limits::admitted(&config, held)?,
        None => Limits::from_config(&config)?,
    };
    let mut original = Command::new(&command[0]);
    original.args(&command[1..]);
    let (mut prepared, enforcement) = guard::prepare(&original, &limits);
    prepared.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    eprintln!(
        "stagehand: {} run under {}; cores {}, nice {}",
        if light { "light" } else { "heavy" },
        enforcement,
        machine::config::show_cores(&limits.cores),
        limits.nice
    );
    let outcome = guard::Guarded::spawn(prepared, enforcement, &limits)?.watch(deadline.map(Duration::from_secs))?;
    Ok(match outcome {
        Outcome::Exited(status) => guard::exit_code(&status),
        Outcome::Stopped { stop, .. } => {
            eprintln!("stagehand: STOPPED ({stop})");
            if stop == machine::Stop::Interrupted { 130 } else { TEMPFAIL }
        }
    })
}

fn sim(a: &SimArgs) -> Result<i32> {
    use stagehand::verify::Status;
    let (config, _) = Config::load()?;
    let config = match &a.profile {
        Some(name) => config.with_profile(name)?,
        None => config,
    };
    guard::catch_interrupts();
    let mut set = Vec::new();
    for kv in &a.set {
        let (k, v) = kv.split_once('=').ok_or_else(|| anyhow::anyhow!("--set is KEY=VALUE"))?;
        set.push((k.to_string(), v.to_string()));
    }
    let options = stagehand::sim::Options {
        root: a.root.clone(),
        evidence: a.evidence.clone(),
        only: a.only.clone(),
        rounds: a.rounds,
        first: a.first,
        hunt: a.hunt,
        seed: a.seed,
        set,
        overlay: None,
        record: a.record,
        compare: a.compare.clone(),
        workers: a.workers,
        game: a.game.clone(),
        instructions: a.instructions,
        wait: if a.no_wait {
            Wait::No
        } else if let Some(s) = a.wait_max {
            Wait::Up(Duration::from_secs(s))
        } else {
            Wait::from_config(&config)
        },
        deadline: a.deadline.map(Duration::from_secs),
    };
    let mut worker = Command::new(std::env::current_exe()?);
    worker.arg("sim-worker");
    let finished = stagehand::sim::run(&options, &config, worker, |note| eprintln!("stagehand: {note}"))?;
    for check in finished.report.checks.iter().filter(|c| c.status != Status::Passed) {
        eprintln!("{:<8} {} {}", check.status.word(), check.name, check.detail);
    }
    for line in &finished.summary {
        println!("{line}");
    }
    if let Some((path, changes)) = &finished.recorded {
        if changes.is_empty() {
            println!("sim: the record in {} already holds what this run measured", path.display());
        } else {
            println!("sim: recorded in {}: {}", path.display(), changes.join("; "));
        }
    }
    println!("sim: report in {}", finished.dir.join("report.md").display());
    let report = &finished.report;
    Ok(if finished.interrupted {
        130
    } else if report.passed() {
        0
    } else if report.count(Status::Failed) > 0 {
        1
    } else {
        TEMPFAIL
    })
}

fn unit(a: &UnitArgs) -> Result<i32> {
    use stagehand::verify::Status;
    let (config, _) = Config::load()?;
    let config = match &a.profile {
        Some(name) => config.with_profile(name)?,
        None => config,
    };
    guard::catch_interrupts();
    let options = stagehand::unit::Options {
        root: a.root.clone(),
        evidence: a.evidence.clone(),
        files: a.files.clone(),
        only: a.only.clone(),
        workers: a.workers,
        game: a.game.clone(),
        timeout_s: a.timeout,
        instructions: a.instructions,
        args: a.args.clone(),
        deadline: a.deadline.map(Duration::from_secs),
    };
    let mut worker = Command::new(std::env::current_exe()?);
    worker.arg("unit-worker");
    let finished = stagehand::unit::run(&options, &config, worker)?;
    for check in finished.report.checks.iter().filter(|c| c.status == Status::NotRun || c.status == Status::Stopped) {
        eprintln!("{:<8} {} {}", check.status.word(), check.name, check.detail);
    }
    for line in &finished.summary {
        println!("{line}");
    }
    println!("unit: report in {}", finished.dir.join("report.md").display());
    let report = &finished.report;
    Ok(if finished.interrupted {
        130
    } else if report.passed() {
        0
    } else if report.count(Status::Failed) > 0 {
        1
    } else {
        TEMPFAIL
    })
}

/// The project a folder belongs to (by default the current folder's).
fn project_named(folder: Option<PathBuf>) -> Result<machine::queue::Project> {
    let folder = match folder {
        Some(f) => {
            anyhow::ensure!(f.is_dir(), "no folder {}", f.display());
            f
        }
        None => std::env::current_dir()?,
    };
    Ok(machine::queue::project_of(&folder))
}

fn status(profile: Option<&str>) -> Result<i32> {
    let (machine, source) = Config::load()?;
    let config = match profile {
        Some(name) => machine.with_profile(name)?,
        None => machine.clone(),
    };
    match (&source, machine::config::config_path()) {
        (Some(path), _) => println!("config: {}", path.display()),
        (None, Some(path)) => println!("config: defaults (no file at {})", path.display()),
        (None, None) => println!("config: defaults"),
    }
    let this = machine::config::Machine::current();
    println!(
        "machine: {:.1} GiB of memory, {} CPUs this process may use ({}) (the defaults are made from these; the file \
         overrides any of them)",
        this.memory_gib,
        this.cpus.len(),
        machine::config::show_cores(&this.cpus)
    );
    for w in &machine.schedule {
        println!("schedule {}", w.summary());
    }
    let clock = machine::config::local_now();
    let minute = clock.as_ref().ok().map(|(m, _)| *m);
    match (&clock, minute.and_then(|m| config.window_at(m))) {
        (Ok((m, zone)), Some(w)) => {
            println!("now ({:02}:{:02} {zone}): in the window {}-{}", m / 60, m % 60, w.from, w.to)
        }
        (Ok((m, zone)), None) if !config.schedule.is_empty() => {
            println!("now ({:02}:{:02} {zone}): in no window, the machine's own limits", m / 60, m % 60)
        }
        (Err(why), _) if !config.schedule.is_empty() => {
            println!("now: {why}, so no window applies: the machine's own limits")
        }
        _ => {}
    }
    if let Some(name) = profile {
        println!("limits: profile {name}");
    }
    let now = config.at_minute(minute);
    let m = &now.memory;
    let available = memory::Probe::new().available_gib();
    println!(
        "memory: {available:.1} GiB available; heavy runs start above {}, everything is stopped below {} and killed below {}; per-run cap {}",
        m.start_above_gib,
        m.stop_below_gib,
        m.kill_below_gib,
        m.run_max_gib.map(|v| format!("{v} GiB")).unwrap_or_else(|| "none".into())
    );
    let hard = match (now.enforce, m.run_max_gib) {
        (machine::config::Enforce::Soft, _) => "soft: the watchdog (enforce = soft)".to_string(),
        (_, max) if cfg!(windows) => {
            machine::Enforcement::JobObject { memory_max: max.map(guard::scope_memory_max) }.to_string()
        }
        (_, None) => "soft: the watchdog (set memory.run_max_gib for a kernel-held cap)".to_string(),
        (_, Some(max)) if guard::systemd_scope_available() => {
            format!("{}", machine::Enforcement::Scope { memory_max: guard::scope_memory_max(max) })
        }
        _ => "soft: the watchdog (no capped scope on this platform)".to_string(),
    };
    println!("enforcement: {hard}");
    let pinning =
        if cfg!(target_os = "macos") { "; macOS cannot pin a process to CPUs, so only nice holds" } else { "" };
    println!(
        "cpu: cores {} ({}), nice {}{pinning}",
        now.cpu.cores,
        machine::config::show_cores(&now.cores()?),
        now.cpu.nice
    );
    println!("lock folder: {}", lock::run_dir().display());
    println!("heavy runs at a time: {}", now.locks.heavy_slots);
    // One look under the admission lock: the slots, the line and the paused projects as they were at one moment.
    let look = lock::look(&config)?;
    for (slot, held) in &look.slots {
        match held {
            None => println!("heavy slot {slot}: free"),
            Some(holder) => println!(
                "heavy slot {slot}: held{}{}",
                holder
                    .as_ref()
                    .map(|h| format!(" by pid {} ({}) of {}", h.pid, h.program, h.project))
                    .unwrap_or_default(),
                // A run keeps the slot it was let into when a window closes, and counts until it ends.
                if *slot >= look.now.locks.heavy_slots {
                    " (beyond the slots of this time; it counts until it ends)"
                } else {
                    ""
                }
            ),
        }
    }
    println!("heavy run now (from {}): {}", machine::queue::this_project().name, look.verdict);
    let waited = |since: u64| {
        let s = look.now_unix.saturating_sub(since);
        if s >= 120 { format!("{} min", s / 60) } else { format!("{s} s") }
    };
    if look.waiting.is_empty() && look.passed_over.is_empty() {
        println!("line: no heavy run waiting");
    }
    for (i, shown) in look.waiting.iter().enumerate() {
        let w = &shown.waiter;
        let state = if !w.fresh(look.now_unix) {
            " (not trying: stopped or hung?)".to_string()
        } else if !shown.could_start {
            format!(" (needs {:.1} GiB)", shown.gate_gib)
        } else {
            String::new()
        };
        println!(
            "line {}: pid {} ({}) of {}, waiting {}{state}",
            i + 1,
            w.pid,
            w.program,
            w.project.name,
            waited(w.since_unix)
        );
    }
    for w in &look.passed_over {
        println!(
            "line (paused): pid {} ({}) of {}, waiting {}",
            w.pid,
            w.program,
            w.project.name,
            waited(w.since_unix)
        );
    }
    for p in &look.paused {
        println!("paused: {} for {}", p.project.name, waited(p.since_unix));
    }
    if now.locks.idle_s > 0 {
        println!(
            "idle sessions: a session with no request for {} gives up its slot when another project waits",
            stagehand::session::span(now.locks.idle_s)
        );
    }
    for (name, p) in &machine.profiles {
        println!("profile {name}: {}", p.summary());
    }
    Ok(0)
}

fn parse_client(s: &str) -> Result<stagehand::session::Client> {
    let (role, username) = match s.split_once(':') {
        Some((role, name)) => (role, Some(name.to_owned())),
        None => (s, None),
    };
    Ok(stagehand::session::Client { role: role.to_owned(), username })
}

fn session_spec(a: &SessionArgs, scenarios: &[stagehand::scenario::Scenario]) -> Result<stagehand::session::Spec> {
    let (w, h) = a.window.split_once('x').ok_or_else(|| anyhow::anyhow!("--window is WIDTHxHEIGHT"))?;
    let mut server_ini = Vec::new();
    for kv in &a.server_ini {
        let (k, v) = kv.split_once('=').ok_or_else(|| anyhow::anyhow!("--server-ini is KEY=VALUE"))?;
        server_ini.push((k.to_string(), v.to_string()));
    }
    let project = a.root.as_deref().map(stagehand::package::Project::read).transpose()?;
    // The command line's roster wins outright. Otherwise a scenario with no roster (no [session], or no clients in
    // it) plays under the session's, and the scenarios that name one must name the same accounts (compared with
    // defaults filled in); without any, the project's.
    let roster = if !a.roster.is_empty() {
        stagehand::session::Roster { clients: a.roster.clone() }
    } else if a.single_player {
        // One single-player game has no accounts: the project's or a scenario's roster is for multiplayer.
        stagehand::session::Roster::default()
    } else {
        let accounts = |r: &stagehand::session::Roster| {
            r.clients.iter().enumerate().map(|(n, c)| (c.username(n), c.role.clone())).collect::<Vec<_>>()
        };
        let mut requested = scenarios.iter().filter_map(|s| s.session.as_ref()).filter(|r| !r.clients.is_empty());
        let scenario = requested.next();
        if let Some(first) = scenario
            && requested.any(|other| accounts(other) != accounts(first))
        {
            anyhow::bail!("scenarios played in one session must request the same roster");
        }
        match scenario {
            Some(roster) => roster.clone(),
            None => project.map(|p| p.session).unwrap_or_default(),
        }
    };
    let clients = a.clients.unwrap_or(u32::try_from(roster.clients.len())?.max(1));
    roster.validate(clients)?;
    let mut spec = stagehand::session::Spec {
        mods: a.mods.clone(),
        clients,
        roster,
        server_ini,
        seed: a.seed.clone(),
        window: (w.parse()?, h.parse()?),
        software_gl: a.software_gl,
        debug: a.debug,
        server_heap_mb: a.server_heap,
        client_heap_mb: a.client_heap,
        single_player: a.single_player,
        start: a.start.clone().unwrap_or_default(),
        no_display: a.no_display,
        tick: a.tick,
        dice: a.dice,
        ..Default::default()
    };
    if let Some(path) = &a.sandbox {
        spec.sandbox = std::fs::read_to_string(path)?;
    }
    spec.check()?;
    Ok(spec)
}

fn parse_tick(s: &str) -> Result<stagehand::session::Tick> {
    stagehand::session::Tick::parse(s)
}

fn parse_start(s: &str) -> Result<stagehand::session::Start> {
    stagehand::session::Start::parse(s)
}

fn show_client_readiness(session: &stagehand::session::Session) {
    for ready in session.client_readiness() {
        let client = ready.client;
        let seconds = ready.after_ms as f64 / 1000.0;
        match ready.fps {
            Some(fps) => eprintln!("stagehand: client{client} ready in {seconds:.3} s ({fps} FPS)"),
            None => eprintln!("stagehand: client{client} ready in {seconds:.3} s (FPS unavailable)"),
        }
    }
}

/// Start the session the arguments describe, or the exit code of why it did not start (75: NOT RUN).
fn start_session(
    a: &SessionArgs,
    spec: &stagehand::session::Spec,
    evidence: &mut stagehand::session::Evidence,
) -> Result<std::result::Result<stagehand::session::Session, i32>> {
    let (config, _) = Config::load()?;
    let config = match &a.profile {
        Some(name) => config.with_profile(name)?,
        None => config,
    };
    guard::catch_interrupts();
    let game = stagehand::game::find(a.game.as_deref())?;
    let wait = if a.no_wait {
        Wait::No
    } else if let Some(s) = a.wait_max {
        Wait::Up(Duration::from_secs(s))
    } else {
        Wait::from_config(&config)
    };
    match stagehand::session::Session::start_attempt(&game, evidence, spec, &config, wait, |note| {
        eprintln!("stagehand: {note}")
    })? {
        Ok(session) => Ok(Ok(session)),
        Err(not_run) => {
            eprintln!("stagehand: NOT RUN ({not_run})");
            Ok(Err(TEMPFAIL))
        }
    }
}

/// Play scenarios in one fresh session and write the report beside its log: 0 all passed, 1 one failed, 75 the
/// machine had no room or its guard stopped the run, or 130 when interrupted while starting or running.
fn play(a: &SessionArgs, scenarios: &[stagehand::scenario::Scenario], require_lockstep: bool) -> Result<i32> {
    use stagehand::verify::{Report, Status};
    let mut report = Report::new();
    let started = std::time::Instant::now();
    let attempts = a.attempts.max(1);
    let mut attempt = 1;
    let spec = session_spec(a, scenarios)?;
    anyhow::ensure!(
        !require_lockstep || (spec.single_player && spec.tick != stagehand::session::Tick::Wall),
        "--require-lockstep needs --single-player and a fixed --tick (1, max, or a numeric rate)"
    );
    for scenario in scenarios {
        scenario.check_clients(spec.clients)?;
    }
    let mut evidence = stagehand::session::Evidence::new(&a.evidence)?;
    let mut session = loop {
        match start_session(a, &spec, &mut evidence) {
            Ok(Ok(s)) => break s,
            Ok(Err(code)) => return Ok(code),
            Err(e) if e.is::<stagehand::session::Interrupted>() => {
                let dir = evidence.claim()?;
                let log = dir.join("events.jsonl");
                report.checks.push(stagehand::verify::Check {
                    name: "session".into(),
                    status: Status::Stopped,
                    detail: format!("{e:#}"),
                    seconds: started.elapsed().as_secs_f64(),
                    log: log.is_file().then_some(log),
                });
                report.write(dir)?;
                return Err(e);
            }
            Err(e) if e.downcast_ref::<stagehand::session::Refused>().is_some() => {
                // The game refused the configuration: trying again would be refused again.
                let detail = format!("{e:#}");
                eprintln!("stagehand: FAILED: {detail}");
                report.checks.push(stagehand::verify::Check {
                    name: "session".into(),
                    status: Status::Failed,
                    detail,
                    seconds: started.elapsed().as_secs_f64(),
                    log: None,
                });
                report.write(evidence.claim()?)?;
                return Ok(1);
            }
            Err(e) => {
                // The session never came up: the machine's or the game's doing as far as can be told, not the
                // mod's failure; its evidence is kept and, while tries remain, the session started anew.
                let detail = format!("{e:#}");
                eprintln!("stagehand: the session did not start (try {attempt} of {attempts}): {detail}");
                let kept = evidence.archive_attempt(attempt)?;
                report.checks.push(stagehand::verify::Check {
                    name: format!("session (try {attempt})"),
                    status: Status::NotRun,
                    detail: match kept {
                        Some(dir) => format!("{detail} (its evidence: {})", dir.display()),
                        None => detail,
                    },
                    seconds: started.elapsed().as_secs_f64(),
                    log: None,
                });
                if attempt >= attempts {
                    report.write(evidence.claim()?)?;
                    eprintln!("stagehand: NOT RUN (the session did not start in {attempts} tries)");
                    return Ok(TEMPFAIL);
                }
                attempt += 1;
            }
        }
    };
    show_client_readiness(&session);
    report.checks.push(stagehand::verify::Check {
        name: "session".into(),
        status: Status::Passed,
        detail: format!("{} client(s) in the game", spec.clients),
        seconds: started.elapsed().as_secs_f64(),
        log: Some(session.dir.join("events.jsonl")),
    });
    let lockstep = require_lockstep.then(|| {
        // In-progress reports cannot pass the strict check before the last client log write.
        let index = report.checks.len();
        report.checks.push(lockstep_report::pending(&session.dir));
        index
    });
    for scenario in scenarios {
        for check in stagehand::scenario::run(&mut session, scenario) {
            eprintln!("{:<8} {} {}", check.status.word(), check.name, check.detail);
            report.checks.push(check);
            report.write(&session.dir)?;
        }
        if guard::interrupted() {
            break;
        }
    }
    let mut interrupted = guard::interrupted();
    let dir = session.dir.clone();
    drop(session);
    if let Some(index) = lockstep {
        interrupted |= guard::interrupted();
        if !interrupted
            && report.checks.iter().enumerate().all(|(i, check)| i == index || check.status == Status::Passed)
        {
            let check = lockstep_report::verify(&dir);
            eprintln!("{:<8} {} {}", check.status.word(), check.name, check.detail);
            report.checks[index] = check;
        }
    }
    report.write(&dir)?;
    eprintln!("stagehand: report in {}", dir.join("report.md").display());
    Ok(if interrupted {
        eprintln!("stagehand: STOPPED (interrupted)");
        130
    } else if report.passed() {
        0
    } else if report.count(Status::Failed) > 0 {
        1
    } else {
        TEMPFAIL
    })
}

fn log(evidence: &std::path::Path, kinds: &[String], source: Option<&str>, follow: bool, json: bool) -> Result<i32> {
    let path = evidence.join("events.jsonl");
    let mut offset = 0usize;
    loop {
        let text = std::fs::read(&path).map_err(|e| anyhow::anyhow!("read {}: {e}", path.display()))?;
        let fresh = String::from_utf8_lossy(&text[offset.min(text.len())..]).into_owned();
        let complete = fresh.rfind('\n').map(|i| i + 1).unwrap_or(0);
        for line in fresh[..complete].lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let kind = v["kind"].as_str().unwrap_or("");
            if !kinds.is_empty() && !kinds.iter().any(|k| k == kind) {
                continue;
            }
            if source.is_some_and(|s| v["source"].as_str() != Some(s)) {
                continue;
            }
            if json {
                println!("{line}");
            } else {
                let mut rest = v.clone();
                for key in ["t_ms", "since_ms", "source", "kind"] {
                    rest.as_object_mut().map(|o| o.remove(key));
                }
                let since = v["since_ms"].as_u64().unwrap_or(0) as f64 / 1000.0;
                println!("{since:>9.3}s {:<8} {:<16} {rest}", v["source"].as_str().unwrap_or(""), kind);
            }
        }
        offset += complete;
        if !follow {
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn a_stop_timeout_reports_a_live_owner_but_not_a_reused_pid() {
    let pid = std::process::id();
    let start = guard::start_time(pid).unwrap();
    let error = wait_for_owner_exit(pid, start, Duration::ZERO).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("session owner pid {pid} is still running 0 s after accepting the stop request")
    );
    wait_for_owner_exit(pid, start + 1, Duration::ZERO).unwrap();
}
