//! `stagehand`: the shared Project Zomboid lab's command.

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
    /// Find the installed game and show what the lab would launch.
    Game {
        /// The folder holding projectzomboid.jar (default: $PZ_GAME_DIR, then the Steam libraries).
        #[arg(long)]
        game: Option<PathBuf>,
    },
}

fn main() {
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("stagehand: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run(cli: Cli) -> Result<i32> {
    match cli.command {
        Cmd::Hold { profile, light, no_wait, wait_max, deadline, command } => {
            hold(profile.as_deref(), light, no_wait, wait_max, deadline, &command)
        }
        Cmd::Status { profile } => status(profile.as_deref()),
        Cmd::Game { game } => {
            let game = stagehand::game::find(game.as_deref())?;
            println!("game: {}", game.dir.display());
            println!("jar: {}", game.jar.display());
            println!("java: {}", game.java.display());
            Ok(0)
        }
    }
}

fn hold(
    profile: Option<&str>,
    light: bool,
    no_wait: bool,
    wait_max: Option<u64>,
    deadline: Option<u64>,
    command: &[String],
) -> Result<i32> {
    let (config, _) = Config::load()?;
    let config = match profile {
        Some(name) => config.with_profile(name)?,
        None => config,
    };
    let limits = Limits::from_config(&config)?;
    guard::catch_interrupts();
    let line = command.join(" ");
    let _held = if light {
        None
    } else {
        let wait = if no_wait {
            Wait::No
        } else if let Some(s) = wait_max {
            Wait::Up(Duration::from_secs(s))
        } else {
            Wait::from_config(&config)
        };
        match machine::start_heavy(&config, &line, wait, |note| eprintln!("stagehand: {note}"))? {
            Ok(held) => {
                for path in &held.missing {
                    eprintln!("stagehand: note: extra lock {} does not exist; not held", path.display());
                }
                Some(held)
            }
            Err(not_run) => {
                eprintln!("stagehand: NOT RUN ({not_run})");
                return Ok(TEMPFAIL);
            }
        }
    };
    let mut original = Command::new(&command[0]);
    original.args(&command[1..]);
    let (mut prepared, enforcement) = guard::prepare(&original, &limits);
    prepared.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    eprintln!(
        "stagehand: {} run under {}; cores {}, nice {}",
        if light { "light" } else { "heavy" },
        enforcement,
        config.cpu.cores,
        config.cpu.nice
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
    if let Some(name) = profile {
        println!("limits: profile {name}");
    }
    let m = &config.memory;
    let available = memory::Probe::new().available_gib();
    println!(
        "memory: {available:.1} GiB available; heavy runs start above {}, everything is stopped below {} and killed below {}; per-run cap {}",
        m.start_above_gib,
        m.stop_below_gib,
        m.kill_below_gib,
        m.run_max_gib.map(|v| format!("{v} GiB")).unwrap_or_else(|| "none".into())
    );
    println!(
        "heavy run now: {}",
        if available > m.start_above_gib {
            "could start".to_string()
        } else {
            format!("would wait ({available:.1} GiB is not above {})", m.start_above_gib)
        }
    );
    let hard = match (config.enforce, m.run_max_gib) {
        (machine::config::Enforce::Soft, _) => "soft: the watchdog (enforce = soft)".to_string(),
        (_, None) => "soft: the watchdog (set memory.run_max_gib for a kernel-held cap)".to_string(),
        (_, Some(max)) if guard::systemd_scope_available() => {
            format!("{}", machine::Enforcement::Scope { memory_max: guard::scope_memory_max(max) })
        }
        _ => "soft: the watchdog (no capped scope on this platform)".to_string(),
    };
    println!("enforcement: {hard}");
    println!("cpu: cores {}, nice {}", config.cpu.cores, config.cpu.nice);
    println!("lock folder: {}", lock::run_dir().display());
    let state = lock::state(&config.locks)?;
    for (slot, held) in &state.slots {
        match held {
            None => println!("heavy slot {slot}: free"),
            Some(Some(h)) => println!("heavy slot {slot}: held by pid {} ({}) in {}", h.pid, h.command, h.cwd),
            Some(None) => println!("heavy slot {slot}: held"),
        }
    }
    for (path, what) in &state.extra {
        println!("extra lock {}: {what}", path.display());
    }
    for (name, p) in &machine.profiles {
        println!("profile {name}: {}", p.summary());
    }
    Ok(0)
}
