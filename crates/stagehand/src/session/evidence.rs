use super::Refused;
use anyhow::{Context, Result, bail};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

fn require_jvm_utf8(path: &Path) -> Result<()> {
    if path.to_str().is_none() {
        bail!("the game session evidence path must resolve to valid UTF-8: {}", path.display());
    }
    Ok(())
}

/// Resolve a future destination without creating any part of it. The JVM receives these paths as text, including
/// the parents of its save cache and temporary directory. Distinct byte paths must never collapse in those args.
fn jvm_destination(input: &Path) -> Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for part in std::path::absolute(input)?.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match resolved.canonicalize() {
                    Ok(canonical) => resolved = canonical,
                    Err(e) if e.kind() == ErrorKind::NotFound => {} // This component can be created later.
                    Err(e) => return Err(e).with_context(|| format!("resolve {}", resolved.display())),
                }
            }
            _ => resolved.push(part.as_os_str()),
        }
    }
    require_jvm_utf8(&resolved)?;
    Ok(resolved)
}

/// A session run's destination, reserved by an exclusive directory creation on its first write.
pub struct Evidence {
    dir: PathBuf,
    claimed: bool,
    mod_roots: Vec<PathBuf>,
}

impl Evidence {
    pub fn new(dir: &Path) -> Result<Self> {
        let mut evidence = Self { dir: dir.to_owned(), claimed: false, mod_roots: Vec::new() };
        evidence.check_destination()?;
        evidence.dir = jvm_destination(dir)?;
        evidence.check_destination()?;
        Ok(evidence)
    }

    /// Reserve an output outside the selected mod sources, including any existing directory aliases.
    pub fn for_mods(dir: &Path, roots: &[PathBuf]) -> Result<Self> {
        let mut evidence = Self::new(dir)?;
        evidence.protect_mod_sources(roots)?;
        Ok(evidence)
    }

    pub(super) fn protect_mod_sources(&mut self, roots: &[PathBuf]) -> Result<()> {
        self.mod_roots = roots.to_vec();
        self.recheck_mod_sources()
    }

    fn recheck_mod_sources(&self) -> Result<()> {
        if !self.mod_roots.is_empty() {
            self.check_mod_destination(&jvm_destination(&self.dir)?)?;
        }
        Ok(())
    }

    fn check_mod_destination(&self, destination: &Path) -> Result<()> {
        for root in &self.mod_roots {
            let source = root.canonicalize().with_context(|| format!("resolve --mod source {}", root.display()))?;
            if destination.starts_with(&source) {
                return Err(Refused(format!(
                    "evidence must be outside selected --mod source {}: {}",
                    source.display(),
                    destination.display()
                ))
                .into());
            }
        }
        Ok(())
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
            self.check_destination()?;
            let destination = jvm_destination(&self.dir)?;
            self.check_mod_destination(&destination)?;
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            match fs::create_dir(&destination) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    bail!("evidence folder already exists: {}", destination.display());
                }
                Err(e) => return Err(e).with_context(|| format!("create {}", destination.display())),
            }
            let canonical = destination.canonicalize()?;
            require_jvm_utf8(&canonical)?;
            self.dir = canonical;
            self.claimed = true;
        } else {
            self.recheck_mod_sources()?;
        }
        Ok(&self.dir)
    }

    /// After a failed start, preserve its files in a fresh sibling before trying again in the same directory.
    pub fn archive_attempt(&self, attempt: u32) -> Result<Option<PathBuf>> {
        if !self.claimed {
            self.check_destination()?;
            return Ok(None);
        }
        self.recheck_mod_sources()?;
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
