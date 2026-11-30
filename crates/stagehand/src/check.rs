//! Lint and format for a mod's Lua, with selene and StyLua linked in, so a mod needs no tool installed. Both read only
//! Lua 5.1, as the game's Kahlua does: `goto`, LuaJIT's literals and later Lua's syntax are syntax errors here as in
//! the game.
//!
//! The project's own `selene.toml` and `stylua.toml` (or `.stylua.toml`) configure them, as they would the tools. A
//! `std` that names a file (`std = "lua51+pz"`) reads `pz.yml` beside `selene.toml`, in selene's own format.

use anyhow::{Context, Result, bail};
use selene_lib::standard_library::StandardLibrary;
use selene_lib::{Checker, CheckerConfig, lints::Severity};
use std::path::{Path, PathBuf};

/// One thing a check found in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub file: PathBuf,
    pub line: usize,
    pub column: usize,
    pub code: String,
    pub message: String,
    pub error: bool,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}:{}: {} [{}] {}",
            self.file.display(),
            self.line,
            self.column,
            if self.error { "error" } else { "warning" },
            self.code,
            self.message
        )
    }
}

/// The Lua files to check: those `paths` name (files, or folders searched through), or else every one under the
/// project's mod folder (`stagehand.toml`'s `[mod] source`).
pub fn lua_files(root: &Path, paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let starts: Vec<PathBuf> = if paths.is_empty() {
        vec![root.join(crate::package::Project::read(root)?.mod_.source)]
    } else {
        paths.to_vec()
    };
    let mut out = Vec::new();
    for start in starts {
        if start.is_file() {
            out.push(start);
            continue;
        }
        let mut stack = vec![start.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
                let path = entry?.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "lua") {
                    out.push(path);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The line and column (from 1) of byte `offset` in `text`.
fn place(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rfind('\n').map(|i| before.len() - i).unwrap_or(before.len() + 1);
    (line, column)
}

/// The library `names` makes (`lua51+pz`): each part laid over those before it, as selene does: `overlay.extend(base)`,
/// where the overlay's own fields win and its `removed: true` fields take the base's away.
fn standard_library(root: &Path, names: &str) -> Result<StandardLibrary> {
    let mut library: Option<StandardLibrary> = None;
    for name in names.split('+') {
        let mut part = match StandardLibrary::from_name(name) {
            Some(builtin) => builtin,
            None => {
                let path = root.join(format!("{name}.yml"));
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("std `{name}` is neither built in nor a file ({})", path.display()))?;
                let own: StandardLibrary =
                    serde_yaml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
                if library.is_none()
                    && let Some(base) = &own.base
                {
                    library = Some(
                        StandardLibrary::from_name(base)
                            .with_context(|| format!("{}: no built-in base `{base}`", path.display()))?,
                    );
                }
                own
            }
        };
        if let Some(under) = library.take() {
            part.extend(under);
        }
        library = Some(part);
    }
    library.context("an empty std")
}

/// Lint `files` with selene under the project's `selene.toml` (or selene's own defaults, with the Lua 5.1 library).
pub fn lint(root: &Path, files: &[PathBuf]) -> Result<Vec<Finding>> {
    let config_path = root.join("selene.toml");
    let config: CheckerConfig<toml::Value> = if config_path.is_file() {
        toml::from_str(&std::fs::read_to_string(&config_path)?)
            .with_context(|| format!("parse {}", config_path.display()))?
    } else {
        CheckerConfig::default()
    };
    let std = standard_library(root, config.std.as_deref().unwrap_or("lua51"))?;
    let checker = Checker::new(config, std).map_err(|e| anyhow::anyhow!("selene: {e}"))?;
    let mut findings = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
        let parsed = full_moon::parse_fallible(&text, full_moon::LuaVersion::lua51());
        if !parsed.errors().is_empty() {
            for error in parsed.errors() {
                let (start, _) = error.range();
                findings.push(Finding {
                    file: file.clone(),
                    line: start.line(),
                    column: start.character(),
                    code: "syntax".into(),
                    message: error.error_message().into_owned(),
                    error: true,
                });
            }
            continue;
        }
        for d in checker.test_on(parsed.ast()) {
            if matches!(d.severity, Severity::Allow) {
                continue;
            }
            let (line, column) = place(&text, d.diagnostic.primary_label.range.0 as usize);
            findings.push(Finding {
                file: file.clone(),
                line,
                column,
                code: d.diagnostic.code.to_string(),
                message: d.diagnostic.message.clone(),
                error: matches!(d.severity, Severity::Error),
            });
        }
    }
    findings.sort_by(|a, b| (&a.file, a.line, a.column).cmp(&(&b.file, b.line, b.column)));
    Ok(findings)
}

/// Format `files` with StyLua under the project's `stylua.toml` (or `.stylua.toml`), reading Lua 5.1. With `check`,
/// change nothing and return the files that are not formatted; otherwise rewrite them and return those rewritten.
pub fn format(root: &Path, files: &[PathBuf], check: bool) -> Result<Vec<PathBuf>> {
    let mut config = stylua_lib::Config::default();
    for name in ["stylua.toml", ".stylua.toml"] {
        let path = root.join(name);
        if path.is_file() {
            config = toml::from_str(&std::fs::read_to_string(&path)?)
                .with_context(|| format!("parse {}", path.display()))?;
            break;
        }
    }
    config.syntax = stylua_lib::LuaVersion::Lua51;
    let mut changed = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
        let formatted = match stylua_lib::format_code(&text, config, None, stylua_lib::OutputVerification::Full) {
            Ok(f) => f,
            Err(e) => bail!("{}: {e}", file.display()),
        };
        if formatted != text {
            if !check {
                std::fs::write(file, &formatted).with_context(|| format!("write {}", file.display()))?;
            }
            changed.push(file.clone());
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn byte_offsets_become_lines_and_columns_from_one() {
        let text = "a\nbc\ndef";
        assert_eq!(place(text, 0), (1, 1));
        assert_eq!(place(text, 3), (2, 2));
        assert_eq!(place(text, 5), (3, 1));
    }
}
