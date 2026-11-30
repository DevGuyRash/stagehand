//! stagehand: a shared lab for Project Zomboid mods.
//!
//! - [`machine`]: the user's limits on this machine, held for every project's lab together (memory guards, the
//!   machine-wide lock, CPUs and priority).
//! - [`game`]: finding the installed game and launching its own JVM.
//! - [`scenario`]: scenarios written as TOML steps, and the lab's own selftest.
//! - [`session`]: a disposable loopback multiplayer session with the lab's fixture, and its event log.
//! - [`verify`]: running a check, judging it by its markers, and the report it ends in.

pub mod game;
pub mod machine;
pub mod scenario;
pub mod session;
pub mod verify;
