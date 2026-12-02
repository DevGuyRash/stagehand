use super::{Config, Duration, PathBuf, TEMPFAIL, Wait, guard};
use anyhow::{Context, Result};
use stagehand::package::Project;
use stagehand::replay;
use stagehand::verify::Status;
use std::process::Command;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Existing session evidence folder containing events.jsonl.
    session: PathBuf,
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// A new folder for replay evidence (default .lab/replay-<time> under the root).
    #[arg(long)]
    evidence: Option<PathBuf>,
    /// Rounds per complete snapshot (defaults to [sim].rounds).
    #[arg(long)]
    rounds: Option<u64>,
    #[arg(long)]
    seed: Option<u32>,
    #[arg(long)]
    workers: Option<usize>,
    #[arg(long)]
    instructions: Option<u64>,
    #[arg(long)]
    game: Option<PathBuf>,
    #[arg(long)]
    profile: Option<String>,
    #[arg(long, conflicts_with = "wait_max")]
    no_wait: bool,
    #[arg(long)]
    wait_max: Option<u64>,
    #[arg(long)]
    deadline: Option<u64>,
}

pub(crate) fn run(a: Args) -> Result<i32> {
    let project = Project::read(&a.root)?;
    let sim = project.sim.context("replay needs [sim] in stagehand.toml")?;
    let replay = project.replay.context("replay needs [replay] in stagehand.toml")?;
    let capture = replay.read(&a.session)?;
    let (config, _) = Config::load()?;
    let config = match a.profile {
        Some(name) => config.with_profile(&name)?,
        None => config,
    };
    let options = replay::Options {
        root: a.root,
        evidence: a.evidence,
        rounds: a.rounds,
        seed: a.seed,
        workers: a.workers,
        game: a.game,
        instructions: a.instructions,
        deadline: a.deadline.map(Duration::from_secs),
        wait: if a.no_wait {
            Wait::No
        } else if let Some(s) = a.wait_max {
            Wait::Up(Duration::from_secs(s))
        } else {
            Wait::from_config(&config)
        },
    };
    let mut worker = Command::new(std::env::current_exe()?);
    worker.arg("sim-worker");
    guard::catch_interrupts();
    let finished =
        replay::run(&options, &config, worker, sim, &replay.metrics, &capture, |s| eprintln!("stagehand: {s}"))?;
    for c in &finished.report.checks {
        if c.status != Status::Passed {
            eprintln!("{} {} {}", c.status.word(), c.name, c.detail);
        }
    }
    for s in finished.summary {
        println!("replay: {s}");
    }
    Ok(if finished.interrupted {
        130
    } else if finished.report.passed() {
        0
    } else if finished.report.count(Status::Failed) > 0 {
        1
    } else {
        TEMPFAIL
    })
}
