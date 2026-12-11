//! A mod's Workshop package, built the same way every time: only what the mod's own allowlist says it ships, checked,
//! laid out as `Contents/mods/<id>`, zipped with fixed times and order, with a manifest of every file's hash.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

/// A mod's `stagehand.toml`: what its package is made of.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    #[serde(rename = "mod")]
    pub mod_: ModSection,
    #[serde(default)]
    pub package: PackageSection,
    #[serde(default)]
    pub session: crate::session::Roster,
    /// The mod's hermetic simulation, if it has one.
    #[serde(default)]
    pub sim: Option<crate::sim::SimSection>,
    /// The decision constants the mod lets `stagehand tune` search, if any.
    #[serde(default)]
    pub tune: Option<crate::tune::TuneSection>,
    /// Fixture events and outcome metrics for replaying game windows.
    #[serde(default)]
    pub replay: Option<crate::replay::ReplaySection>,
    /// The mod's unit tests, if it has them.
    #[serde(default)]
    pub unit: Option<crate::unit::UnitSection>,
    /// Measurements from recorded sessions.
    pub calibrate: Option<crate::calibrate::Calibration>,
    /// The game facts the mod reads and the engine code it watches, if any.
    #[serde(default)]
    pub facts: Option<crate::facts::FactsSection>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModSection {
    /// The mod's folder (the one holding `42/mod.info`), from the project's root.
    pub source: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageSection {
    /// What the package may hold, as paths within the mod's folder: `*` is any name, `**` any number of folders.
    pub allow: Vec<String>,
    /// Files from the project's root laid beside the mod's folder in the package (`LICENSE`, say).
    pub extra: Vec<PathBuf>,
    /// Refuse Lua source that is not plain ASCII.
    pub ascii_lua: bool,
    /// Where the package is written, from the project's root.
    pub out: PathBuf,
}

impl Default for PackageSection {
    fn default() -> Self {
        PackageSection {
            allow: vec![
                "mod.info".into(),
                "*/mod.info".into(),
                "**/*.png".into(),
                "common/media/lua/**/*.lua".into(),
                "common/media/lua/shared/Translate/**/*.txt".into(),
            ],
            extra: Vec::new(),
            ascii_lua: false,
            out: "dist".into(),
        }
    }
}

impl Project {
    pub fn read(root: &Path) -> Result<Project> {
        let path = root.join("stagehand.toml");
        let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        Self::parse(&path, &text)
    }

    pub(crate) fn parse(path: &Path, text: &str) -> Result<Project> {
        toml::from_str(text).with_context(|| format!("parse {}", path.display()))
    }
}

/// Whether `path` (with `/` between its parts) matches `pattern` (`*` one name's characters, `**` any folders).
pub fn matches(pattern: &str, path: &str) -> bool {
    fn parts(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => parts(&p[1..], s) || (!s.is_empty() && parts(p, &s[1..])),
            (Some(pp), Some(ss)) => name(pp.as_bytes(), ss.as_bytes()) && parts(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn name(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => name(&p[1..], s) || (!s.is_empty() && name(p, &s[1..])),
            (Some(a), Some(b)) => a == b && name(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let p: Vec<&str> = pattern.split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    parts(&p, &s)
}

/// Every regular file under `root`, sorted, refusing links and special files (a package holds real bytes).
fn files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
            let path = entry?.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                bail!("a symbolic link in the mod: {}", path.display());
            }
            if meta.is_dir() {
                stack.push(path);
            } else {
                crate::game::require_regular_mod_leaf(&path, meta.file_type())?;
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub zip: String,
    pub zip_sha256: String,
    pub files: Vec<Entry>,
}

/// The `modversion=` of the mod's `42/mod.info`.
fn mod_version(mod_root: &Path) -> Result<String> {
    let info = crate::game::read_mod_info(&mod_root.join("42/mod.info"))?;
    Ok(info
        .lines()
        .find_map(|l| l.strip_prefix("modversion=").map(|v| v.trim().to_string()))
        .unwrap_or_else(|| "0".into()))
}

/// Build the package of the project at `root`: `<out>/<id>-<version>.zip` and `<out>/manifest.json`.
pub fn build(root: &Path) -> Result<Manifest> {
    let project = Project::read(root)?;
    if let Some(calibration) = &project.calibrate {
        calibration.checked_aside(root, &project)?;
    }
    let source = root.join(&project.mod_.source);
    let id = crate::game::mod_id(&source)?;
    let version = mod_version(&source)?;
    let mut chosen = Vec::new();
    let mut refused = Vec::new();
    for path in files(&source)? {
        let rel = path.strip_prefix(&source)?.to_string_lossy().replace('\\', "/");
        if project.package.allow.iter().any(|p| matches(p, &rel)) {
            chosen.push((format!("Contents/mods/{id}/{rel}"), path));
        } else {
            refused.push(rel);
        }
    }
    if !refused.is_empty() {
        bail!(
            "not allowed in the package ({} file(s); widen [package] allow if they belong): {}",
            refused.len(),
            refused.join(", ")
        );
    }
    for extra in &project.package.extra {
        let path = root.join(extra);
        if !path.is_file() {
            bail!("extra file missing: {}", path.display());
        }
        let name = extra.file_name().context("an extra file has a name")?.to_string_lossy();
        chosen.push((format!("Contents/mods/{id}/{name}"), path));
    }
    if project.package.ascii_lua {
        for (name, path) in &chosen {
            if name.ends_with(".lua") && !std::fs::read(path)?.is_ascii() {
                bail!("not plain ASCII: {name}");
            }
        }
    }
    chosen.sort();
    let out = root.join(&project.package.out);
    std::fs::create_dir_all(&out)?;
    let zip_name = format!("{id}-{version}.zip");
    let zip_path = out.join(&zip_name);
    let tmp = out.join(format!("{zip_name}.tmp"));
    let mut entries = Vec::new();
    {
        let file = std::fs::File::create(&tmp)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(0o644);
        for (name, path) in &chosen {
            let bytes = std::fs::read(path)?;
            zip.start_file(name.as_str(), options)?;
            zip.write_all(&bytes)?;
            entries.push(Entry { path: name.clone(), bytes: bytes.len() as u64, sha256: hex(&Sha256::digest(&bytes)) });
        }
        zip.finish()?;
    }
    std::fs::rename(&tmp, &zip_path)?;
    let zip_sha256 = hex(&Sha256::digest(std::fs::read(&zip_path)?));
    let manifest = Manifest { id, version, zip: zip_name, zip_sha256, files: entries };
    std::fs::write(out.join("manifest.json"), serde_json::to_string_pretty(&manifest)? + "\n")?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn allow_patterns_match_names_and_folders() {
        assert!(matches("mod.info", "mod.info"));
        assert!(matches("*/mod.info", "42/mod.info"));
        assert!(!matches("*/mod.info", "a/b/mod.info"));
        assert!(matches("**/*.png", "poster.png"));
        assert!(matches("**/*.png", "42/media/ui/icon.png"));
        assert!(matches("common/media/lua/**/*.lua", "common/media/lua/client/A/B.lua"));
        assert!(!matches("common/media/lua/**/*.lua", "common/media/scripts/a.txt"));
        assert!(!matches("common/media/lua/client/*.lua", "common/media/lua/client/A/B.lua"));
    }
}
