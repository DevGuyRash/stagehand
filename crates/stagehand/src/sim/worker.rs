//! The child process that plays a simulation's rounds: kahlua-rs's worker pool running stagehand's driver.
//!
//! The lab starts it under the machine's guard (`stagehand sim-worker --spec <file>`), so the run's cores, priority,
//! memory cap and deadline are held by the same guard as every other run. Each line a worker prints goes to standard
//! output as `<worker>\t<line>`; the child's own lines are `lab\t<line>`.

use super::{DRIVER, Environment, escape};
use anyhow::{Context, Result, anyhow};
use kahlua::{ErrorKind, Lua, Script, pool, runner};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;

/// What the child is to run, written by the lab into the run's evidence folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerSpec {
    pub environment: Environment,
    /// The install the `pz` environment is built from.
    pub game_dir: Option<PathBuf>,
    /// The module roots `require` searches, in order (the install's own folders follow them in `pz`).
    pub roots: Vec<PathBuf>,
    /// The driver's `ARGS`.
    pub args: Vec<String>,
    pub workers: usize,
    /// Each worker's limit on VM instructions.
    pub instructions: Option<u64>,
    /// Each worker's limit on its live heap, in bytes.
    pub memory_per_worker: Option<usize>,
}

impl WorkerSpec {
    pub fn read(path: &std::path::Path) -> Result<WorkerSpec> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }
}

fn say(line: &str) {
    let _ = writeln!(std::io::stdout().lock(), "lab\t{line}");
}

/// Play the rounds: true when every worker ended by itself, false when one raised, hit a limit or panicked.
pub fn work(spec: &WorkerSpec) -> Result<bool> {
    let mut roots = spec.roots.clone();
    let game = match spec.environment {
        Environment::Kahlua2 => {
            say("STAGEHAND-ENVIRONMENT\tkahlua2: upstream Kahlua2's environment");
            None
        }
        Environment::Pz => {
            let game = spec.game_dir.clone().ok_or_else(|| anyhow!("the pz environment needs the game's folder"))?;
            let (_, build) = kahlua_pz::profile_build(&game)
                .map_err(|e| anyhow!("the game's Kahlua from {}: {e}", game.display()))?;
            say(&format!(
                "STAGEHAND-ENVIRONMENT\t{}",
                escape(&format!(
                    "pz: the game's Kahlua from {} ({}; its stdlib.lua {} the one checked against {})",
                    game.display(),
                    build.kahlua_version,
                    if build.as_checked { "is" } else { "is not" },
                    build.checked
                ))
            ));
            roots.extend(kahlua_pz::game_roots(&game));
            Some(game)
        }
    };
    let require = runner::Require::new(roots);
    let state = || match &game {
        None => Ok(Lua::new()),
        Some(dir) => kahlua_pz::profile(dir),
    };
    let setup = |lua: &mut Lua, _worker: usize| -> Result<(), kahlua::Error> {
        require.register(lua)?;
        lua.set_instruction_limit(spec.instructions);
        lua.set_memory_limit(spec.memory_per_worker);
        Ok(())
    };
    let script = Script { source: DRIVER, name: Some("stagehand-sim") };
    let results = pool::run_streaming(spec.workers.max(1), state, setup, &script, &spec.args, |index, line| {
        // Each physical line carries its worker, so nothing a module prints can pass for another worker's line.
        let mut out = std::io::stdout().lock();
        for piece in line.split('\n') {
            let _ = writeln!(out, "{index}\t{}", piece.trim_end_matches('\r'));
        }
    });
    let mut all_ended = true;
    for (index, result) in results.iter().enumerate() {
        let (status, error) = match &result.error {
            None => ("ok", String::new()),
            Some(e) => {
                all_ended = false;
                let status = match e.kind {
                    ErrorKind::Memory
                    | ErrorKind::InstructionLimit
                    | ErrorKind::Interrupt
                    | ErrorKind::StackOverflow => "limit",
                    ErrorKind::Panic => "panic",
                    _ => "error",
                };
                let mut text = e.to_string();
                if !e.traceback.is_empty() && !text.contains(&e.traceback) {
                    text = format!("{text}\n{}", e.traceback);
                }
                (status, text)
            }
        };
        say(&format!(
            "STAGEHAND-WORKER\t{index}\t{status}\t{}\t{}\t{}",
            result.instructions,
            result.wall_time.as_millis(),
            escape(&error)
        ));
    }
    Ok(all_ended)
}
