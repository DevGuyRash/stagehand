//! Pin only the selected staged mod files in a repeated cold series, not the mutable live source.

use super::{Interrupted, Refused, files};
use crate::package::hex;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Retained for a whole cold series, including retries of a failed process start.
#[derive(Default)]
pub struct FreshModInputs {
    expected: Option<[u8; 32]>,
    changed: bool,
}

impl FreshModInputs {
    /// The ordered selected trees' staged relative paths and file contents, if a snapshot was pinned.
    pub fn sha256(&self) -> Option<String> {
        self.expected.map(|hash| hex(&hash))
    }

    /// Whether a later staging disagreed with the pin. It never becomes a comparable series again.
    pub fn changed(&self) -> bool {
        self.changed
    }

    pub(super) fn verify(&mut self, staged: &Path, ids: &[String]) -> Result<()> {
        let seen = fingerprint(staged, ids).context("fingerprint the staged fresh-round mod inputs")?;
        if let Some(expected) = self.expected {
            if expected != seen {
                self.changed = true;
                return Err(Refused(format!(
                    "fresh-round selected mod inputs changed (expected SHA-256 {}, staged {}); start a new series to compare the new inputs",
                    hex(&expected),
                    hex(&seen),
                ))
                .into());
            }
        } else {
            self.expected = Some(seen);
        }
        Ok(())
    }
}

fn fingerprint(staged: &Path, ids: &[String]) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update(b"stagehand/staged-mod-inputs/v1\0");
    digest.update((ids.len() as u64).to_le_bytes());
    let mut buf = [0_u8; 16 * 1024];
    for id in ids {
        field(&mut digest, id.as_bytes());
        let root = staged.join(id);
        let paths = files(&root)?;
        digest.update((paths.len() as u64).to_le_bytes());
        for path in paths {
            // Staging copies only files. Preserve relative filename bytes rather than a lossy display name.
            field(&mut digest, path.strip_prefix(&root)?.as_os_str().as_encoded_bytes());
            let mut file = File::open(&path).with_context(|| format!("open staged file {}", path.display()))?;
            let mut content = Sha256::new();
            loop {
                Interrupted::check()?;
                let n = file.read(&mut buf).with_context(|| format!("read staged file {}", path.display()))?;
                if n == 0 {
                    break;
                }
                content.update(&buf[..n]);
            }
            digest.update(content.finalize());
        }
    }
    Ok(digest.finalize().into())
}

fn field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}
