use anyhow::{Context, Result, bail};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// A session run's destination, reserved by an exclusive directory creation on its first write.
pub struct Evidence {
    dir: PathBuf,
    claimed: bool,
}

impl Evidence {
    pub fn new(dir: &Path) -> Result<Self> {
        let evidence = Self { dir: dir.to_owned(), claimed: false };
        evidence.check_destination()?;
        Ok(evidence)
    }

    fn check_destination(&self) -> Result<()> {
        match fs::symlink_metadata(&self.dir) {
            Ok(_) => bail!("evidence folder already exists: {}", self.dir.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("inspect {}", self.dir.display())),
        }
    }

    /// Create the directory once. It stays in place throughout this run's retries and final report.
    pub fn claim(&mut self) -> Result<&Path> {
        if !self.claimed {
            if let Some(parent) = self.dir.parent() {
                fs::create_dir_all(parent)?;
            }
            match fs::create_dir(&self.dir) {
                Ok(()) => self.claimed = true,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    bail!("evidence folder already exists: {}", self.dir.display());
                }
                Err(e) => return Err(e).with_context(|| format!("create {}", self.dir.display())),
            }
            self.dir = self.dir.canonicalize()?;
        }
        Ok(&self.dir)
    }

    /// After a failed start, preserve its files in a fresh sibling before trying again in the same directory.
    pub fn archive_attempt(&self, attempt: u32) -> Result<Option<PathBuf>> {
        if !self.claimed {
            self.check_destination()?;
            return Ok(None);
        }
        let entries = fs::read_dir(&self.dir)?.collect::<std::io::Result<Vec<_>>>()?;
        if entries.is_empty() {
            return Ok(None);
        }
        let name = self.dir.file_name().context("session evidence must name a folder")?;
        for n in u64::from(attempt).. {
            let mut sibling = name.to_owned();
            sibling.push(format!(".failed-{n}"));
            let backup = self.dir.with_file_name(sibling);
            match fs::create_dir(&backup) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).with_context(|| format!("create backup {}", backup.display())),
            }
            for entry in entries {
                fs::rename(entry.path(), backup.join(entry.file_name()))
                    .with_context(|| format!("preserve {} in {}", entry.path().display(), backup.display()))?;
            }
            return Ok(Some(backup));
        }
        unreachable!("backup numbers exhausted")
    }
}
