//! Finding the installed game and launching its own bundled JVM.
//!
//! Discovery follows LuaBuddy's (`crates/luabuddy-cli/src/discovery.rs`): an explicit folder, then `$PZ_GAME_DIR`,
//! then every Steam library that Steam's `libraryfolders.vdf` lists.

use crate::display_path;
use crate::machine::Limits;
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::fs::{self, Metadata, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// An installed game: the folder holding `projectzomboid.jar`, and its bundled `java`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub dir: PathBuf,
    pub jar: PathBuf,
    pub java: PathBuf,
}

const JAVA: &str = if cfg!(windows) { "java.exe" } else { "java" };

/// The game in `path` (or in its `projectzomboid` or `java` folder), if one is there.
pub fn game_in(path: &Path) -> Option<Game> {
    for dir in [path.to_path_buf(), path.join("projectzomboid"), path.join("java")] {
        let jar = dir.join("projectzomboid.jar");
        if !jar.is_file() {
            continue;
        }
        let Ok(dir) = dir.canonicalize() else { continue };
        let java =
            [dir.join("jre64/bin").join(JAVA), dir.join("../jre64/bin").join(JAVA)].into_iter().find(|j| j.is_file());
        if let Some(java) = java {
            let java = java.canonicalize().unwrap_or(java);
            return Some(Game { jar: dir.join("projectzomboid.jar"), dir, java });
        }
    }
    None
}

/// The quoted strings of a Valve `.vdf` file, in order (keys and values alike), with its `\\` and `\"` escapes read.
pub fn vdf_strings(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut value = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' if matches!(chars.peek(), Some('\\' | '"')) => {
                    value.push(chars.next().expect("an escaped character"))
                }
                _ => value.push(c),
            }
        }
        result.push(value);
    }
    result
}

/// Steam's own folders on this platform.
pub fn steam_roots() -> BTreeSet<PathBuf> {
    let mut roots = BTreeSet::new();
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.extend([
            home.join(".local/share/Steam"),
            home.join(".steam/steam"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
            home.join("Library/Application Support/Steam"),
        ]);
    }
    #[cfg(windows)]
    for key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(path) = std::env::var_os(key) {
            roots.insert(PathBuf::from(path).join("Steam"));
        }
    }
    roots
}

/// Every Steam library under `roots` (the roots themselves and those their `libraryfolders.vdf` lists).
pub fn libraries(roots: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let mut found: BTreeSet<PathBuf> = roots.clone();
    for root in roots {
        if let Ok(text) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
            found.extend(vdf_strings(&text).windows(2).filter(|p| p[0] == "path").map(|p| PathBuf::from(&p[1])));
        }
    }
    found.into_iter().collect()
}

/// The game: in `explicit`, else in `$PZ_GAME_DIR`, else the one installed in a Steam library.
pub fn find(explicit: Option<&Path>) -> Result<Game> {
    let configured = explicit.map(Path::to_path_buf).or_else(|| std::env::var_os("PZ_GAME_DIR").map(PathBuf::from));
    if let Some(dir) = configured {
        return match game_in(&dir) {
            Some(game) => Ok(game),
            None => bail!("no Project Zomboid (projectzomboid.jar beside jre64/bin/{JAVA}) in {}", display_path(&dir)),
        };
    }
    let searched = libraries(&steam_roots());
    let found: BTreeSet<_> = searched
        .iter()
        .filter_map(|lib| game_in(&lib.join("steamapps/common/ProjectZomboid")))
        .map(|g| g.dir.clone())
        .collect();
    match found.len() {
        1 => Ok(game_in(found.iter().next().expect("one game")).expect("found before")),
        n => {
            let list = |label: &str, paths: &mut dyn Iterator<Item = &PathBuf>| -> String {
                paths.map(|p| format!("\n  {label} {}", display_path(p))).collect()
            };
            bail!(
                "pass --game or set PZ_GAME_DIR: Steam has {n} Project Zomboid installs{}{}",
                list("found", &mut found.iter()),
                list("searched", &mut searched.iter())
            )
        }
    }
}

/// The environment variables a user's own Java tooling could leak into the game's JVM through.
pub const SCRUBBED: &[&str] =
    &["JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS", "JAVA_OPTS", "CLASSPATH", "LD_PRELOAD"];

/// The native library path the game's own launcher gives its JVM on Linux.
pub fn library_path(game: &Game) -> String {
    format!("{0}:{0}/natives:{0}/jre64/lib", game.dir.display())
}

/// A `java` command for the game's own JVM, in the game's folder, with the launcher's module flags and its native
/// libraries on the path, inherited Java options removed, and the collector and the JVM's idea of how many CPUs it
/// has kept to the lab's cores. Run it through `machine::guard::prepare` to hold it to the machine's limits.
pub fn java(game: &Game, limits: &Limits) -> Command {
    let mut command = Command::new(&game.java);
    for key in SCRUBBED {
        command.env_remove(key);
    }
    #[cfg(target_os = "linux")]
    command.env("LD_LIBRARY_PATH", library_path(game));
    command.current_dir(&game.dir);
    command.args(["-XX:+UseSerialGC", &format!("-XX:ActiveProcessorCount={}", limits.cores.len().max(1))]);
    command.args([
        "--enable-native-access=ALL-UNNAMED",
        "--add-exports=java.base/jdk.internal.misc=ALL-UNNAMED",
        &format!("-Djava.library.path=.{}natives", if cfg!(windows) { ";" } else { ":" }),
    ]);
    command
}

// This is line-oriented metadata, not a content asset. One MiB leaves generous room for descriptions and
// translations while bounding allocation before a session is admitted. This is a lab limit, not a game format rule.
const MAX_MOD_INFO_BYTES: u64 = 1024 * 1024;

fn check_mod_info_size(path: &Path, bytes: u64) -> Result<()> {
    if bytes > MAX_MOD_INFO_BYTES {
        bail!("Build 42 mod descriptor exceeds {MAX_MOD_INFO_BYTES} bytes: {}", path.display());
    }
    Ok(())
}

fn check_mod_info_file(path: &Path, meta: Metadata) -> Result<()> {
    if !meta.is_file() {
        bail!("not a regular Build 42 mod descriptor: {}", path.display());
    }
    check_mod_info_size(path, meta.len())
}

/// Read the descriptor as text, following a regular link destination as before. The tree walkers
/// separately reject symbolic links in mod inputs.
pub(crate) fn read_mod_info(path: &Path) -> Result<String> {
    let read = || format!("read {}", path.display());
    check_mod_info_file(path, fs::metadata(path).with_context(read)?)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // No change for regular files. Do not wait for a writer if a FIFO replaced the checked name.
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = opts.open(path).with_context(read)?;
    check_mod_info_file(path, file.metadata().with_context(read)?)?;
    let mut content = Vec::new();
    file.take(MAX_MOD_INFO_BYTES + 1).read_to_end(&mut content).with_context(read)?;
    check_mod_info_size(path, content.len() as u64)?;
    String::from_utf8(content).with_context(read)
}

/// The package and session walkers only admit regular leaves after identifying directories and links.
pub(crate) fn require_regular_mod_leaf(path: &Path, kind: fs::FileType) -> Result<()> {
    anyhow::ensure!(kind.is_file(), "non-regular file in the mod: {}", path.display());
    Ok(())
}

/// The `id=` of a mod's Build 42 `mod.info` (`<mod>/42/mod.info`).
pub fn mod_id(mod_root: &Path) -> Result<String> {
    let path = mod_root.join("42/mod.info");
    let info = read_mod_info(&path)?;
    match info.lines().find_map(|l| l.strip_prefix("id=").map(|id| id.trim().to_string())) {
        Some(id) if !id.is_empty() => Ok(id),
        _ => bail!("no id= in {}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_info_accepts_unicode_and_refuses_even_a_valid_id_in_an_oversized_descriptor() {
        use std::io::Write;

        let mod_root = tempfile::tempdir().unwrap();
        let folder = mod_root.path().join("42");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("mod.info");
        let mut entry = fs::File::create(&path).unwrap();
        entry.write_all("id=Demo é 名\nmodversion=2.1\n".as_bytes()).unwrap();
        entry.set_len(MAX_MOD_INFO_BYTES).unwrap();
        drop(entry);
        assert_eq!(mod_id(mod_root.path()).unwrap(), "Demo é 名");

        OpenOptions::new().write(true).open(&path).unwrap().set_len(MAX_MOD_INFO_BYTES + 1).unwrap();
        let error = mod_id(mod_root.path()).unwrap_err();
        assert!(error.to_string().contains("descriptor exceeds 1048576 bytes"), "{error:#}");
    }

    #[test]
    fn mod_info_rejects_a_descriptor_that_is_not_a_regular_file() {
        let mod_root = tempfile::tempdir().unwrap();
        fs::create_dir_all(mod_root.path().join("42/mod.info")).unwrap();
        let error = mod_id(mod_root.path()).unwrap_err();
        assert!(error.to_string().contains("not a regular Build 42 mod descriptor"), "{error:#}");
    }

    #[cfg(unix)]
    #[test]
    fn mod_walkers_share_the_regular_leaf_check() {
        // Only inspect type metadata. This test does not open a device or create an IPC endpoint.
        let special = Path::new("/dev/null");
        let err = require_regular_mod_leaf(special, fs::symlink_metadata(special).unwrap().file_type()).unwrap_err();
        assert!(err.to_string().contains("non-regular file in the mod"), "{err:#}");

        let regular = tempfile::NamedTempFile::new().unwrap();
        require_regular_mod_leaf(regular.path(), regular.as_file().metadata().unwrap().file_type()).unwrap();
    }

    #[test]
    fn vdf_strings_keep_windows_paths_spaces_and_escapes() {
        let text = r#""libraryfolders" { "1" { "path" "D:\\Steam Library" "label" "say \"hi\"" } }"#;
        assert_eq!(vdf_strings(text), vec!["libraryfolders", "1", "path", r"D:\Steam Library", "label", r#"say "hi""#]);
    }
}
