use anyhow::Result;
use stagehand::machine::{Config, Wait, guard};
use stagehand::{tune, verify::Status};
use std::{path::PathBuf, process::Command, time::Duration};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// New folder for the search journal and each trial's simulation evidence.
    #[arg(long)]
    evidence: Option<PathBuf>,
    /// Replace the changed numeric literals only after a held-out gain.
    #[arg(long)]
    write: bool,
    /// Override the simulation seed for both blocks.
    #[arg(long)]
    seed: Option<u32>,
    #[arg(long)]
    profile: Option<String>,
    #[arg(long)]
    game: Option<PathBuf>,
    #[arg(long)]
    workers: Option<usize>,
    /// VM instruction budget per worker in each trial.
    #[arg(long)]
    instructions: Option<u64>,
    /// Maximum seconds per simulation, after its memory and slot wait.
    #[arg(long)]
    trial_deadline: Option<u64>,
    #[arg(long, conflicts_with = "wait_max")]
    no_wait: bool,
    /// Maximum seconds each trial may wait for a heavy slot and memory.
    #[arg(long)]
    wait_max: Option<u64>,
}

pub fn run(a: Args) -> Result<i32> {
    let (mut machine, _) = Config::load()?;
    if let Some(name) = a.profile {
        machine = machine.with_profile(&name)?;
    }
    let wait = if a.no_wait {
        Wait::No
    } else if let Some(s) = a.wait_max {
        Wait::Up(Duration::from_secs(s))
    } else {
        Wait::from_config(&machine)
    };
    guard::catch_interrupts();
    let exe = std::env::current_exe()?;
    let worker = || {
        let mut c = Command::new(&exe);
        c.arg("sim-worker");
        c
    };
    let options = tune::Options {
        root: a.root,
        evidence: a.evidence,
        seed: a.seed,
        write: a.write,
        game: a.game,
        wait,
        workers: a.workers,
        instructions: a.instructions,
        trial_deadline: a.trial_deadline.map(Duration::from_secs),
    };
    let done = tune::run(&options, &machine, worker, |note| eprintln!("stagehand: {note}"))?;
    for line in &done.summary {
        println!("tune: {line}");
    }
    println!("tune: {} ({})", done.decision, done.evidence.join("tune.jsonl").display());
    Ok(if done.interrupted {
        130
    } else {
        match done.status {
            Status::Passed => 0,
            Status::Failed => 1,
            _ => super::TEMPFAIL,
        }
    })
}
