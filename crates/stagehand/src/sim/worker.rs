//! The child process that plays a simulation's rounds: kahlua-rs's worker pool running stagehand's driver.
//!
//! The lab starts it under the machine's guard (`stagehand sim-worker --spec <file>`), so the run's cores, priority,
//! memory cap and deadline are held by the same guard as every other run. Each line a worker prints goes to standard
//! output as `<worker>\t<line>`; the child's own lines are `lab\t<line>`.

use super::{DRIVER, Environment, escape};
use crate::lua;
use anyhow::{Context, Result};
use kahlua::{Ctx, Error, Lua, Ret, Script, Value, pool, runner};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What the child is to run, written by the lab into the run's evidence folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerSpec {
    pub environment: Environment,
    #[serde(default)]
    pub watch_sources: bool,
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

pub(crate) fn private_source(path: &Path) -> bool {
    path.components().any(|part| {
        let name = part.as_os_str();
        name.eq_ignore_ascii_case(".lab") || name.eq_ignore_ascii_case(".git")
    })
}

pub(crate) fn private_under_roots(roots: &[PathBuf], path: &Path) -> bool {
    roots.iter().any(|root| path.strip_prefix(root).is_ok_and(private_source))
}

type Violation = Arc<Mutex<Option<String>>>;

fn watched_require(ctx: &mut Ctx<'_>) -> Result<Ret, Error> {
    let name_ref = ctx.check_str(1, "require")?;
    let Value::Table(loaded) = ctx.upvalue(2) else { unreachable!("watched require has a loaded-name cache") };
    let key = Value::Str(name_ref);
    let cached = !ctx.heap().rawget(loaded, key).is_nil();
    if !cached {
        let name = ctx.heap().string(name_ref).to_utf8_lossy();
        let Value::Userdata(watched) = ctx.upvalue(1) else { unreachable!("watched require has source roots") };
        let (roots, violation) = ctx
            .heap()
            .userdata::<(Vec<PathBuf>, Violation)>(watched)
            .expect("watched require has source roots and violation state");
        if let Some(relative) = runner::module_path(&name) {
            let found = roots.iter().enumerate().map(|(i, root)| (i, root.join(&relative))).find(|(_, p)| p.is_file());
            if private_source(&relative)
                || found.is_some_and(|(i, path)| {
                    // The first root is the trial's own overlay.
                    i != 0 && path.canonicalize().is_ok_and(|real| private_under_roots(&roots[1..], &real))
                })
            {
                let message = format!("tune cannot require {name} from .lab or .git");
                *violation.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message.clone());
                return Err(Error::runtime(message));
            }
        }
    }
    let results = ctx.call(ctx.upvalue(0), &[key])?;
    for &value in &results {
        ctx.push(value)?;
    }
    if !cached {
        ctx.heap().rawset(loaded, key, Value::Bool(true))?;
    }
    Ok(Ret::Values(results.len()))
}

fn watch_require(lua: &mut Lua, roots: &[PathBuf], violation: &Violation) -> Result<(), Error> {
    let watched = lua.heap_mut().new_userdata((roots.to_vec(), violation.clone()))?;
    let original = lua.get_global("require");
    let loaded = lua.create_table()?;
    let check =
        lua.create_closure("require", watched_require, &[original, Value::Userdata(watched), Value::Table(loaded)])?;
    lua.set_global("require", Value::Function(check))
}

/// Play the rounds: true when every worker ended by itself, false when one raised, hit a limit or panicked.
pub fn work(spec: &WorkerSpec) -> Result<bool> {
    let game = match spec.environment {
        Environment::Pz => spec.game_dir.as_deref(),
        Environment::Kahlua2 => None,
    };
    lua::emit("lab", &format!("STAGEHAND-ENVIRONMENT\t{}", escape(&lua::describe(spec.environment, game)?)));
    let require = runner::Require::new(lua::roots(spec.environment, game, &spec.roots));
    let workers = spec.workers.max(1);
    let violations: Vec<Violation> = (0..workers).map(|_| Arc::default()).collect();
    let state = || lua::state(game);
    let setup = |lua: &mut Lua, worker: usize| -> Result<(), kahlua::Error> {
        require.register(lua)?;
        if spec.watch_sources {
            watch_require(lua, require.roots(), &violations[worker])?;
        }
        lua.set_instruction_limit(spec.instructions);
        lua.set_memory_limit(spec.memory_per_worker);
        Ok(())
    };
    let script = Script { source: DRIVER, name: Some("stagehand-sim") };
    let results = pool::run_streaming(workers, state, setup, &script, &spec.args, |index, line| {
        lua::emit(&index.to_string(), line)
    });
    let mut all_ended = true;
    for (index, result) in results.iter().enumerate() {
        let violation = violations[index].lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let (status, error) = match (violation, &result.error) {
            (Some(message), _) => {
                all_ended = false;
                ("error", message)
            }
            (None, None) => ("ok", String::new()),
            (None, Some(e)) => {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_cached_module_stays_loaded_even_if_its_path_now_targets_ignored_evidence() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let overlay = root.join("overlay");
        let source = root.join("source");
        std::fs::create_dir_all(source.join(".lab")).unwrap();
        std::fs::write(source.join("Flag.lua"), "return false").unwrap();
        std::fs::write(source.join(".lab/hidden.lua"), "return true").unwrap();
        let require = runner::Require::new([overlay, source.clone()]);
        let mut lua = lua::state(None).unwrap();
        let violation = Arc::default();
        require.register(&mut lua).unwrap();
        watch_require(&mut lua, require.roots(), &violation).unwrap();
        let chunk = lua.load("return require('Flag')", "cached test").unwrap();
        assert_eq!(lua.call(chunk, &[]).unwrap(), [Value::Bool(false)]);
        std::fs::remove_file(source.join("Flag.lua")).unwrap();
        std::os::unix::fs::symlink(".lab/hidden.lua", source.join("Flag.lua")).unwrap();
        assert_eq!(lua.call(chunk, &[]).unwrap(), [Value::Bool(false)]);
        assert!(violation.lock().unwrap().is_none());
        let uncached = lua.load("return require('./Flag')", "uncached test").unwrap();
        assert!(lua.call(uncached, &[]).unwrap_err().to_string().contains("from .lab or .git"));
    }
}
