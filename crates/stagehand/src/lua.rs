//! What `sim` and `unit` share about running Lua in kahlua-rs: the environment a state is built in and the install it
//! is read from, the child process the states run in under the machine's guard, the line protocol between them, and
//! the evidence folder a run writes into.

use crate::display_path;
use crate::machine::{Enforcement, Limits, Outcome, guard};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::time::Duration;

/// The Kahlua environment a state is built in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    /// The game's own: its `stdlib.lua`, natives and limits, read from the install.
    #[default]
    Pz,
    /// Upstream Kahlua2's.
    Kahlua2,
}

impl std::fmt::Display for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Environment::Pz => "pz",
            Environment::Kahlua2 => "kahlua2",
        })
    }
}

/// A fresh state: the game's Kahlua from the install in `game`, or upstream Kahlua2's when there is none.
pub fn state(game: Option<&Path>) -> std::result::Result<kahlua::Lua, kahlua::Error> {
    match game {
        None => Ok(kahlua::Lua::new()),
        Some(dir) => kahlua_pz::profile(dir),
    }
}

/// What the environment is, said once per run: for `pz`, the install and whether its `stdlib.lua` is the one
/// kahlua-pz was checked against. Fails when the install's Kahlua cannot be built.
pub fn describe(environment: Environment, game: Option<&Path>) -> Result<String> {
    match (environment, game) {
        (Environment::Kahlua2, _) => Ok("kahlua2: upstream Kahlua2's environment".to_string()),
        (Environment::Pz, None) => bail!("the pz environment needs the game's folder"),
        (Environment::Pz, Some(game)) => {
            let (_, build) = kahlua_pz::profile_build(game)
                .map_err(|e| anyhow!("the game's Kahlua from {}: {e}", display_path(game)))?;
            Ok(format!(
                "pz: the game's Kahlua from {} ({}; its stdlib.lua {} the one checked against {})",
                display_path(game),
                build.kahlua_version,
                if build.as_checked { "is" } else { "is not" },
                build.checked
            ))
        }
    }
}

/// The module roots `require` searches in `environment`: the ones given, then the install's own `media/lua` folders.
pub fn roots(environment: Environment, game: Option<&Path>, given: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = given.to_vec();
    if let (Environment::Pz, Some(game)) = (environment, game) {
        roots.extend(kahlua_pz::game_roots(game));
    }
    roots
}

/// How a state's error is reported: `limit` (instructions, memory, the stack, an interrupt), `panic`, or `error`.
pub fn error_status(e: &kahlua::Error) -> &'static str {
    use kahlua::ErrorKind;
    match e.kind {
        ErrorKind::Memory | ErrorKind::InstructionLimit | ErrorKind::Interrupt | ErrorKind::StackOverflow => "limit",
        ErrorKind::Panic => "panic",
        _ => "error",
    }
}

/// A state's error with its traceback, as Kahlua words them.
pub fn error_text(e: &kahlua::Error) -> String {
    let text = e.to_string();
    if !e.traceback.is_empty() && !text.contains(&e.traceback) { format!("{text}\n{}", e.traceback) } else { text }
}

/// The install the `pz` environment is built from: only its `stdlib.lua` is read, so no JVM is needed.
pub fn game_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    let holds = |dir: &Path| dir.join("stdlib.lua").is_file();
    if let Some(dir) = explicit {
        return [dir.to_path_buf(), dir.join("projectzomboid"), dir.join("java")]
            .into_iter()
            .find(|d| holds(d))
            .with_context(|| format!("{} holds no stdlib.lua", display_path(dir)));
    }
    if let Ok(game) = crate::game::find(None)
        && holds(&game.dir)
    {
        return Ok(game.dir);
    }
    kahlua_pz::find_game_dir().context("no install found: give --game or set PZ_GAME_DIR")
}

/// The game's jar, for its API: in the folder given (or its `projectzomboid` or `java` folder, as `game::game_in`
/// looks), else in the install the lab finds. Only the jar is read, so no JVM is needed.
pub fn game_jar(explicit: Option<&Path>) -> Result<PathBuf> {
    const JAR: &str = "projectzomboid.jar";
    if let Some(dir) = explicit {
        return [dir.to_path_buf(), dir.join("projectzomboid"), dir.join("java")]
            .into_iter()
            .map(|d| d.join(JAR))
            .find(|jar| jar.is_file())
            .with_context(|| format!("{} holds no {JAR}", display_path(dir)));
    }
    if let Ok(game) = crate::game::find(None) {
        return Ok(game.jar);
    }
    kahlua_pz::find_game_dir().map(|d| d.join(JAR)).context("no install found: give --game or set PZ_GAME_DIR")
}

/// Folders from a project's configuration, from its root, each of which must exist.
pub fn project_dirs(root: &Path, listed: &[PathBuf], what: &str) -> Result<Vec<PathBuf>> {
    listed
        .iter()
        .map(|dir| {
            let path = root.join(dir);
            path.canonicalize().with_context(|| format!("{what}: {}", path.display()))
        })
        .collect()
}

/// Worker threads: as many as asked, else one per core the machine's configuration gives the lab.
pub fn workers(explicit: Option<usize>, limits: &Limits) -> usize {
    explicit
        .unwrap_or_else(|| {
            if limits.cores.is_empty() {
                std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
            } else {
                limits.cores.len()
            }
        })
        .max(1)
}

/// Each state's limit on its live heap: a share of the run's memory cap, where the machine sets one.
pub fn memory_per_state(limits: &Limits, workers: usize) -> Option<usize> {
    limits.run_max_gib.map(|gib| (gib * 0.8 / workers.max(1) as f64 * 1024.0 * 1024.0 * 1024.0) as usize)
}

/// A field of a protocol line: `%`, tab and line breaks as `%XX`.
pub fn escape(text: &str) -> String {
    text.replace('%', "%25").replace('\t', "%09").replace('\n', "%0A").replace('\r', "%0D")
}

pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let decoded = match rest.get(i + 1..i + 3) {
            Some("25") => Some('%'),
            Some("09") => Some('\t'),
            Some("0A") => Some('\n'),
            Some("0D") => Some('\r'),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[i + 3..];
            }
            None => {
                out.push('%');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Print one line of a child's output, `<source>\t<line>` for each physical line, so that nothing a script prints can
/// pass for another source's line.
pub fn emit(source: &str, line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    for piece in line.split('\n') {
        let _ = writeln!(out, "{source}\t{}", piece.trim_end_matches('\r'));
    }
}

/// The run's evidence folder, made by this run alone: creating it fails if it exists, so two runs never share one.
/// Without one given, it is `.lab/<prefix>-<time>` in the project's root.
pub fn evidence_dir(root: &Path, explicit: Option<&Path>, prefix: &str) -> Result<PathBuf> {
    let make = |dir: &Path| -> std::io::Result<()> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(dir)
    };
    if let Some(dir) = explicit {
        return match make(dir) {
            Ok(()) => Ok(dir.to_path_buf()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!("{} already exists; give each run a folder of its own", dir.display())
            }
            Err(e) => Err(e).with_context(|| format!("create {}", dir.display())),
        };
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let base = root.join(".lab").join(format!("{prefix}-{secs}"));
    for n in 1.. {
        let dir = if n == 1 { base.clone() } else { PathBuf::from(format!("{}-{n}", base.display())) };
        match make(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", dir.display())),
        }
    }
    unreachable!("the folders to try never run out")
}

/// Write a file whole: never left half written.
pub fn write_whole(path: &Path, text: &str) -> Result<()> {
    // A name of its own beside the file, so no file of the project's is ever the one written or removed.
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.stagehand-{}.tmp", std::process::id()));
    let written = std::fs::write(&tmp, text)
        .with_context(|| format!("write {}", tmp.display()))
        .and_then(|()| std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display())));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// The last lines of a file, joined: what a child said on its way out.
pub fn tail(path: &Path, lines: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let kept: Vec<&str> = text.lines().rev().take(lines).collect();
    kept.into_iter().rev().collect::<Vec<_>>().join(" / ")
}

/// Run `command` under the guard, its errors into `stderr` and its output handed to `read` (on a thread of its own)
/// as it comes; `banner` is said once the guard's enforcement is known, and `exited` is called the moment the child has
/// ended (to give back a heavy slot), before what is left of its output is read. The run's outcome, and what `read`
/// made.
pub fn run_child<T: Send + 'static>(
    command: &Command,
    limits: &Limits,
    deadline: Option<Duration>,
    stderr: &Path,
    banner: impl FnOnce(&Enforcement),
    exited: impl FnOnce(),
    read: impl FnOnce(ChildStdout) -> Result<T> + Send + 'static,
) -> Result<(Outcome, T)> {
    let (mut prepared, enforcement) = guard::prepare(command, limits);
    let errors = std::fs::File::create(stderr).with_context(|| format!("create {}", stderr.display()))?;
    prepared.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(errors);
    banner(&enforcement);
    let mut guarded = guard::Guarded::spawn(prepared, enforcement, limits)?;
    let stdout = guarded.take_stdout().context("the child's output was not piped")?;
    let reader = std::thread::spawn(move || read(stdout));
    let outcome = guarded.watch(deadline)?;
    exited();
    let made = reader.join().map_err(|_| anyhow!("the output reader panicked"))??;
    Ok((outcome, made))
}

/// A double as Lua 5.1 reads back the same number. A negative zero is computed, since Lua's compiler folds a
/// constant -0 into an equal 0 elsewhere in the module; NaN and the infinities likewise.
pub(crate) fn lua_number(v: f64) -> String {
    if v.is_nan() {
        "0 / 0".into()
    } else if v.is_infinite() {
        if v > 0.0 { "math.huge".into() } else { "-math.huge".into() }
    } else if v == 0.0 && v.is_sign_negative() {
        "-1 / math.huge".into()
    } else {
        format!("{v}")
    }
}

/// A string as a Lua 5.1 literal, every byte of it ASCII so the game's Kahlua and Lua 5.1 read it alike: a control
/// character or non-ASCII UTF-8 byte as a three-digit `\ddd`, so no digit after it can join it.
pub(crate) fn lua_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.bytes().map(char::from) {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(c),
            c => out.push_str(&format!("\\{:03}", c as u32)),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_is_escaped_as_the_protocol_writes_it() {
        assert_eq!(escape("a\tb%c\nd\re"), "a%09b%25c%0Ad%0De");
        assert_eq!(unescape("a%09b%25c%0Ad%0De"), "a\tb%c\nd\re");
        assert_eq!(unescape("50% off %zz"), "50% off %zz", "a % that begins no escape stays");
    }

    #[test]
    fn a_field_survives_its_escapes() {
        for text in ["plain", "tab\there", "line\nbreak\r", "100%", "%25 already", "%", "%0", "a%09b"] {
            assert_eq!(unescape(&escape(text)), text);
            assert!(!escape(text).contains(['\t', '\n', '\r']));
        }
    }
}
