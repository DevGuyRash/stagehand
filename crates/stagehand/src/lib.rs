//! stagehand: a shared lab for Project Zomboid mods.
//!
//! - [`machine`]: the user's limits on this machine, held for every project's lab together (memory guards, the
//!   machine-wide lock, CPUs and priority).
//! - [`check`]: lint (selene) and format (StyLua) for a mod's Lua, linked in, reading Lua 5.1 only.
//! - [`facts`]: named values read from the game's classes and data files into a generated module, and fingerprints of watched engine
//!   code with `--check` and `--accept-engine`.
//! - [`game`]: finding the installed game and launching its own JVM.
//! - [`game_api`]: the game's Lua API (exposed classes, their methods, global functions), read from its jar.
//! - [`lua`]: what `sim` and `unit` share about kahlua-rs: environments, the guarded child, the line protocol.
//! - [`package`]: a mod's Workshop package, built the same way every time, with a manifest of hashes.
//! - [`scenario`]: scenarios written as TOML steps, and the lab's own selftest.
//! - [`session`]: a disposable loopback multiplayer session with the lab's fixture, and its event log.
//! - [`sim`]: hermetic simulations of a mod's own world, played round by round in kahlua-rs: the ratchet, the hunt,
//!   fingerprints compared between runs.
//! - [`unit`]: a mod's test files, each in a fresh kahlua-rs state, with Lua 5.1's `package` and `require`.
//! - [`std_gen`]: selene's standard library for the game, generated from the installed game.
//! - [`verify`]: running a check, judging it by its markers, and the report it ends in.

use std::borrow::Cow;
use std::path::Path;

pub mod calibrate;
pub mod check;
pub mod facts;
pub mod game;
pub mod game_api;
pub mod lua;
pub mod machine;
pub mod package;
pub mod replay;
pub mod scenario;
pub mod session;
pub mod sim;
pub mod std_gen;
pub mod tune;
pub mod unit;
pub mod verify;

/// A game file in messages and reports. Only native separators are translated;
/// a backslash in a Unix filename is part of its name.
pub fn display_path(path: &Path) -> Cow<'_, str> {
    let name = path.to_string_lossy();
    if cfg!(windows) { forward_slashes(name) } else { name }
}

pub(crate) fn forward_slashes(name: Cow<'_, str>) -> Cow<'_, str> {
    if name.contains('\\') { Cow::Owned(name.replace('\\', "/")) } else { name }
}

/// The fake install the library's own tests read (shared with the command's tests).
#[cfg(test)]
#[path = "../tests/support/fake_game.rs"]
mod fake_game;

mod resampling;
