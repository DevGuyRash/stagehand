//! The child process that runs a mod's test files: each file in a fresh kahlua-rs state of its own, on worker threads
//! that take the next file as they finish one.
//!
//! The lab starts it under the machine's guard (`stagehand unit-worker --spec <file>`). Each line a file prints goes to
//! standard output as `<file index>\t<line>`; when a file ends, the child says how as
//! `lab\tSTAGEHAND-FILE\t<index>\t<status>\t<ms>\t<instructions>\t<error>`, the status `ok`, `error`, `limit`,
//! `timeout` or `panic`.

use crate::display_path;
use crate::game_api::Api;
use crate::lua::{self, Environment, escape};
use anyhow::{Context, Result};
use kahlua::{Ctx, Lua, Ret, Value, runner};
use serde::{Deserialize, Serialize};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Lua 5.1's `package` and a `require` that honours it, run before each file.
const PRELUDE: &str = include_str!("prelude.lua");

/// What the child is to run, written by the lab into the run's evidence folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnitSpec {
    pub environment: Environment,
    /// The install the `pz` environment is built from.
    pub game_dir: Option<PathBuf>,
    /// The module roots `require` searches, in order; the install's own folders follow them in `pz`, then each test
    /// file's own folder.
    pub roots: Vec<PathBuf>,
    /// The test files, in the order they are taken.
    pub files: Vec<PathBuf>,
    /// Every file's `ARGS`.
    pub args: Vec<String>,
    pub workers: usize,
    /// How long one file may run before it is stopped.
    pub timeout_s: u64,
    /// Each file's limit on VM instructions.
    pub instructions: Option<u64>,
    /// Each file's limit on its live heap, in bytes.
    pub memory_per_state: Option<usize>,
    /// The game's API (`crate::game_api::Api` as JSON), when the files have doubles.
    #[serde(default)]
    pub api: Option<PathBuf>,
}

impl UnitSpec {
    pub fn read(path: &Path) -> Result<UnitSpec> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }
}

/// The file a worker is running, since when, and the flag that stops it.
type Slot = Mutex<Option<(Instant, Arc<AtomicBool>, usize)>>;

/// How long a file past its time may take to stop once asked, before the child ends it the hard way.
const GRACE: Duration = Duration::from_secs(10);

/// Run every file: true when every one ended by itself.
pub fn work(spec: &UnitSpec) -> Result<bool> {
    let game = match spec.environment {
        Environment::Pz => spec.game_dir.as_deref(),
        Environment::Kahlua2 => None,
    };
    lua::emit("lab", &format!("STAGEHAND-ENVIRONMENT\t{}", escape(&lua::describe(spec.environment, game)?)));
    let api = match &spec.api {
        Some(path) => {
            let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
            Some(Arc::new(serde_json::from_str::<Api>(&text).with_context(|| format!("parse {}", path.display()))?))
        }
        None => None,
    };
    let api = api.as_ref();
    let workers = spec.workers.clamp(1, spec.files.len().max(1));
    let next = AtomicUsize::new(0);
    let all_ended = AtomicBool::new(true);
    let finished = AtomicBool::new(false);
    let slots: Vec<Slot> = (0..workers).map(|_| Mutex::new(None)).collect();
    let timeout = Duration::from_secs(spec.timeout_s.max(1));
    std::thread::scope(|scope| -> Result<()> {
        let (slots, finished) = (&slots, &finished);
        // Stops a file still running past its time: Kahlua then raises an interrupt in it at its next call or loop. A
        // file that does not stop within the grace (one held in a native function that never looks at the flag) ends
        // the child: that file is said to have timed out, and the files still running or waiting never finish.
        scope.spawn(move || {
            while !finished.load(Ordering::Relaxed) {
                for slot in slots {
                    if let Some((since, flag, index)) = &*slot.lock().unwrap_or_else(PoisonError::into_inner) {
                        if since.elapsed() >= timeout {
                            flag.store(true, Ordering::Relaxed);
                        }
                        if since.elapsed() >= timeout + GRACE {
                            lua::emit(
                                "lab",
                                &format!(
                                    "STAGEHAND-FILE\t{index}\ttimeout\t{}\t0\t{}",
                                    since.elapsed().as_millis(),
                                    escape("it did not stop when asked, so the run was ended")
                                ),
                            );
                            std::process::exit(1);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        // The watchdog runs until `finished`, so it is set on every way out of here, a worker that never started too.
        let mut threads = Vec::new();
        let mut refused = None;
        for slot in slots {
            let (next, all_ended) = (&next, &all_ended);
            let spawned = std::thread::Builder::new().stack_size(kahlua::LARGE_STACK).spawn_scoped(scope, move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = spec.files.get(index) else { break };
                    let started = Instant::now();
                    let ended = catch_unwind(AssertUnwindSafe(|| run_file(spec, game, api, index, file, slot)))
                        .unwrap_or_else(|payload| Err(("panic", 0, panic_text(&*payload))));
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = None;
                    let (status, instructions, error) = match ended {
                        Ok(instructions) => ("ok", instructions, String::new()),
                        Err(failed) => failed,
                    };
                    if status != "ok" {
                        all_ended.store(false, Ordering::Relaxed);
                    }
                    lua::emit(
                        "lab",
                        &format!(
                            "STAGEHAND-FILE\t{index}\t{status}\t{}\t{instructions}\t{}",
                            started.elapsed().as_millis(),
                            escape(&error)
                        ),
                    );
                }
            });
            match spawned {
                Ok(thread) => threads.push(thread),
                Err(e) => {
                    refused = Some(e);
                    break;
                }
            }
        }
        let started = threads.len();
        for thread in threads {
            let _ = thread.join();
        }
        finished.store(true, Ordering::Relaxed);
        match refused {
            // The workers that did start took every file between them.
            Some(e) if started == 0 => Err(e.into()),
            _ => Ok(()),
        }
    })?;
    Ok(all_ended.load(Ordering::Relaxed))
}

/// How a file failed: its status, the instructions it ran, and why.
type Failed = (&'static str, u64, String);

/// One file in a fresh state: the instructions it ran, or how it failed.
fn run_file(
    spec: &UnitSpec,
    game: Option<&Path>,
    api: Option<&Arc<Api>>,
    index: usize,
    file: &Path,
    slot: &Slot,
) -> Result<u64, Failed> {
    let setup = |e: kahlua::Error| ("error", 0, format!("setting up the state: {}", lua::error_text(&e)));
    let mut lua = lua::state(game).map_err(setup)?;
    let source = index.to_string();
    lua.set_output(Box::new(move |line| lua::emit(&source, line)));
    runner::set_args(&mut lua, &spec.args).map_err(setup)?;
    runner::register_clock(&mut lua).map_err(setup)?;
    // The project's roots, then the file's own folder, then (in pz) the game's own: a test's doubles beside it shadow
    // the game's module of the same name.
    let mut roots = spec.roots.clone();
    if let Some(folder) = file.parent() {
        roots.push(folder.to_path_buf());
    }
    let roots = lua::roots(spec.environment, game, &roots);
    install_prelude(&mut lua, roots).map_err(setup)?;
    super::doubles::install(&mut lua, api).map_err(setup)?;
    lua.set_instruction_limit(spec.instructions);
    lua.set_memory_limit(spec.memory_per_state);
    let stop = lua.interrupt_handle();
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), stop.clone(), index));
    let text = std::fs::read(file).map_err(|e| ("error", 0, format!("read {}: {e}", display_path(file))))?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let before = lua.instructions();
    let ran = lua.load(&String::from_utf8_lossy(&text), &name).and_then(|chunk| lua.call(chunk, &[]));
    let instructions = lua.instructions() - before;
    // Past its time it failed, even if a pcall in it caught the interrupt and the file went on to its end.
    if stop.load(Ordering::Relaxed) {
        let why = ran.err().map(|e| lua::error_text(&e)).unwrap_or_else(|| "it caught the stop and ended".into());
        return Err(("timeout", instructions, why));
    }
    match ran {
        Ok(_) => Ok(instructions),
        Err(e) => Err((lua::error_status(&e), instructions, lua::error_text(&e))),
    }
}

/// Run the prelude with `find` over `roots` and `open`.
fn install_prelude(lua: &mut Lua, roots: Vec<PathBuf>) -> Result<(), kahlua::Error> {
    let roots = lua.heap_mut().new_userdata(roots)?;
    let find = lua.create_closure("find", find, &[Value::Userdata(roots)])?;
    let open = lua.create_closure("open", open, &[])?;
    let prelude = lua.load(PRELUDE, "stagehand-unit")?;
    lua.call(prelude, &[Value::Function(find), Value::Function(open)])?;
    Ok(())
}

/// The chunk in the file at `path`, compiled as kahlua-rs's own `require` compiles one, if it is a file.
fn compile(ctx: &mut Ctx<'_>, path: &Path) -> Result<Option<kahlua::FnRef>, kahlua::Error> {
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(path).map_err(|e| kahlua::Error::runtime(format!("{}: {e}", display_path(path))))?;
    let chunk_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let proto = kahlua_compiler::compile(&String::from_utf8_lossy(&bytes), &chunk_name)
        .map_err(|e| kahlua::Error::runtime(e.into_message()))?;
    let env = ctx.globals();
    Ok(Some(ctx.load_proto(&proto, &chunk_name, env)?))
}

/// `open(path)`: the chunk in the file at `path` (relative to the project's root), or nil and that it is not there.
fn open(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let path_ref = ctx.check_str(1, "require")?;
    let path = PathBuf::from(ctx.heap().string(path_ref).to_utf8_lossy());
    match compile(ctx, &path)? {
        Some(function) => {
            ctx.push(Value::Function(function))?;
            Ok(Ret::Values(1))
        }
        None => {
            ctx.push(Value::Nil)?;
            ctx.push_str(&format!("\n\tno file '{}'", display_path(&path)))?;
            Ok(Ret::Values(2))
        }
    }
}

/// `find(name)`: the first `<root>/<name>.lua` among the roots, compiled as kahlua-rs's own `require` compiles it; or
/// nil and the files it looked for.
fn find(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let name_ref = ctx.check_str(1, "require")?;
    let name = ctx.heap().string(name_ref).to_utf8_lossy();
    let Value::Userdata(roots) = ctx.upvalue(0) else {
        return Err(ctx.error_str("find was registered without its roots"));
    };
    let roots = ctx.heap().userdata::<Vec<PathBuf>>(roots).cloned().unwrap_or_default();
    let Some(relative) = runner::module_path(&name) else {
        ctx.push(Value::Nil)?;
        ctx.push_str("\n\tnot a name a root can hold")?;
        return Ok(Ret::Values(2));
    };
    let mut looked = String::new();
    for root in &roots {
        let path = root.join(&relative);
        if let Some(function) = compile(ctx, &path)? {
            ctx.push(Value::Function(function))?;
            return Ok(Ret::Values(1));
        }
        looked.push_str(&format!("\n\tno file '{}'", display_path(&path)));
    }
    ctx.push(Value::Nil)?;
    ctx.push_str(&looked)?;
    Ok(Ret::Values(2))
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panicked".to_string())
}
