//! The mod opts a flat Lua number table into tuning. Retain byte ranges so a write only edits the
//! numeric literals selected by the search, including in a file with other, fixed constants.
use super::{Parameter, Values};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

pub(super) struct Constants {
    path: PathBuf,
    source: String,
    slots: BTreeMap<String, Range<usize>>,
    pub initial: Values,
}

impl Constants {
    pub fn read(root: &Path, file: &Path, parameters: &BTreeMap<String, Parameter>) -> Result<Self> {
        ensure!(
            file.extension().is_some_and(|ext| ext == "lua")
                && file.components().all(|c| matches!(c, Component::Normal(_))),
            "tune.file must be a project-relative Lua file"
        );
        let path = root.canonicalize()?.join(file);
        ensure!(
            path.canonicalize().with_context(|| format!("open {}", path.display()))? == path,
            "tune.file must not follow a symlink"
        );
        ensure!(path.is_file(), "tune.file must be a regular file");
        let source = std::fs::read_to_string(&path)?;
        let entry =
            Regex::new(r#"^\s*\["([A-Za-z0-9_.-]+)"\]\s*=\s*(-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)\s*,\s*$"#)?;
        let mut lines = source.split_inclusive('\n').scan(0usize, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some((start, line))
        });
        ensure!(
            lines.next().map(|(_, line)| line.trim()) == Some("-- stagehand tune"),
            "tune.file must start with '-- stagehand tune'"
        );
        let mut opened = false;
        let mut closed = false;
        let mut keys = BTreeSet::new();
        let mut initial = Values::new();
        let mut slots = BTreeMap::new();
        for (offset, line) in lines {
            // A quoted key may contain "--". Only the part after that key can begin a comment.
            let tail = if line.trim_start().starts_with("[\"") {
                line.split_once("\"]").context("unterminated tune.file key")?.1
            } else {
                line
            };
            let code = match tail.split_once("--") {
                Some((_, comment)) => {
                    let long =
                        comment.strip_prefix('[').is_some_and(|rest| rest.trim_start_matches('=').starts_with('['));
                    ensure!(!long, "tune.file accepts single-line comments only");
                    &line[..line.len() - comment.len() - 2]
                }
                None => line,
            };
            match code.trim() {
                "" => continue,
                "return {" if !opened => opened = true,
                "}" if opened && !closed => closed = true,
                _ => {
                    ensure!(opened && !closed, "expected a single return table in {}", path.display());
                    let caps = entry.captures(code).context("tune.file expects one [\"key\"] = number, per line")?;
                    let key = caps.get(1).unwrap().as_str();
                    ensure!(keys.insert(key), "duplicate key {key} in tune.file");
                    if let Some(p) = parameters.get(key) {
                        let literal = caps.get(2).unwrap();
                        let value: f64 = literal.as_str().parse()?;
                        p.validate(key, value)?;
                        slots.insert(key.to_owned(), offset + literal.start()..offset + literal.end());
                        initial.insert(key.to_owned(), value);
                    }
                }
            }
        }
        ensure!(closed, "unfinished table in tune.file");
        for key in parameters.keys() {
            ensure!(initial.contains_key(key), "declared parameter {key} is missing from tune.file");
        }
        Ok(Self { path, source, slots, initial })
    }

    /// The file as it was read.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The file as it reads with `values`: only the literals of values that moved are replaced.
    pub fn render(&self, values: &Values) -> String {
        let mut edits: Vec<_> = values
            .iter()
            .filter(|(key, v)| self.initial[*key] != **v)
            .map(|(key, value)| (self.slots[key].clone(), value))
            .collect();
        edits.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
        let mut updated = self.source.clone();
        for (span, value) in edits {
            updated.replace_range(span, &value.to_string());
        }
        updated
    }

    pub fn write(&self, values: &Values) -> Result<()> {
        ensure!(
            self.path.canonicalize()? == self.path && std::fs::read_to_string(&self.path)? == self.source,
            "tune.file changed during search"
        );
        let permissions = std::fs::metadata(&self.path)?.permissions();
        crate::lua::write_whole(&self.path, &self.render(values))?;
        // The file keeps the permissions it had.
        std::fs::set_permissions(&self.path, permissions)?;
        Ok(())
    }
}
