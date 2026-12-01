//! The child process that plays a simulation's rounds: kahlua-rs's worker pool running stagehand's driver.
//!
//! The lab starts it under the machine's guard (`stagehand sim-worker --spec <file>`), so the run's cores, priority,
//! memory cap and deadline are held by the same guard as every other run. Each line a worker prints goes to standard
//! output as `<worker>\t<line>`; the child's own lines are `lab\t<line>`.

use super::{DRIVER, Environment, escape};
use crate::lua;
use anyhow::{Context, Result};
use kahlua::{Lua, Script, pool, runner};
use serde::{Deserialize, Serialize};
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

/// Play the rounds: true when every worker ended by itself, false when one raised, hit a limit or panicked.
pub fn work(spec: &WorkerSpec) -> Result<bool> {
    let game = match spec.environment {
        Environment::Pz => spec.game_dir.as_deref(),
        Environment::Kahlua2 => None,
    };
    lua::emit("lab", &format!("STAGEHAND-ENVIRONMENT\t{}", escape(&lua::describe(spec.environment, game)?)));
    let require = runner::Require::new(lua::roots(spec.environment, game, &spec.roots));
    let state = || lua::state(game);
    let setup = |lua: &mut Lua, _worker: usize| -> Result<(), kahlua::Error> {
        require.register(lua)?;
        lua.set_instruction_limit(spec.instructions);
        lua.set_memory_limit(spec.memory_per_worker);
        Ok(())
    };
    let script = Script { source: DRIVER, name: Some("stagehand-sim") };
    let results = pool::run_streaming(spec.workers.max(1), state, setup, &script, &spec.args, |index, line| {
        lua::emit(&index.to_string(), line)
    });
    let mut all_ended = true;
    for (index, result) in results.iter().enumerate() {
        let (status, error) = match &result.error {
            None => ("ok", String::new()),
            Some(e) => {
                all_ended = false;
                (lua::error_status(e), lua::error_text(e))
            }
        };
        lua::emit(
            "lab",
            &format!(
                "STAGEHAND-WORKER\t{index}\t{status}\t{}\t{}\t{}",
                result.instructions,
                result.wall_time.as_millis(),
                escape(&error)
            ),
        );
    }
    Ok(all_ended)
}
