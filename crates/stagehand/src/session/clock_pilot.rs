//! Safety gate for the private day-length pilot. Do not infer clock semantics on a different game build.

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// PZ 42.22.2, Steam build 26486631: day length changes native world time without multiplying the physics getter.
const GAME_TIME_SHA256: &str = "521cd059ae06c7f63de2ed2069f0b9bc5aaadabfbd712f01043678b49a01cf47";
const MAX_CLASS_BYTES: u64 = 1024 * 1024;

pub(super) fn check_game(jar: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(BufReader::new(File::open(jar)?)).context("open the game's jar")?;
    let mut bytes = Vec::new();
    archive
        .by_name("zombie/GameTime.class")
        .context("the game's jar has no GameTime class")?
        .take(MAX_CLASS_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_CLASS_BYTES, "the game's GameTime class is too large");
    let hash = crate::package::hex(&Sha256::digest(bytes));
    ensure!(
        hash == GAME_TIME_SHA256,
        "unverified GameTime class ({hash}); the pilot requires the checked 42.22.2 build"
    );
    Ok(())
}
