use super::Media;
use crate::display_path;
use anyhow::{Context, Result, bail, ensure};
use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

pub(in crate::facts) const TRANSLATION_WATCHES: &[&str] = &[
    "zombie.core.Translator.<clinit>",
    "zombie.core.Translator.loadFiles",
    "zombie.core.Translator.forLanguageStack",
    "zombie.core.Translator.tryFillMapFromFile",
    "zombie.core.Translator.formatFixer",
    "zombie.core.Translator.getTextInternal",
    "zombie.core.Translator.getText",
    "zombie.core.Translator.reportMissingArgumentsFromPastAbuse",
    "zombie.core.Translator.fixupArgs",
    "zombie.core.Translator.getDisplayItemName",
    "zombie.core.Translator.getItemNameFromFullType",
    "zombie.core.Translator.getItemEvolvedRecipeName",
    "zombie.core.Translator.getRecipeName",
    "zombie.core.Translator.getRecipeGroupName",
    "zombie.core.Translator.getMoveableDisplayName",
    "zombie.core.Translator$1.<init>",
    "zombie.core.Languages.init",
    "zombie.core.Languages.loadTranslateDirectory",
    "zombie.core.Languages.loadLanguageDirectory",
    "zombie.core.Languages.getByName",
    "zombie.core.LanguageFile.<init>",
    "zombie.util.StringUtils.isNullOrEmpty",
    "zombie.util.StringUtils.isNullOrWhitespace",
    "zombie.util.StringUtils.isWhitespace",
];

// Translator$1 defines the tables. Translator.getTextInternal routes general text by prefix.
// The remaining tables have specialized accessors and require an explicit file.
const TABLES: &[(&str, &[&str])] = &[
    ("UI", &["UI_"]),
    ("Moodles", &["Moodles_"]),
    ("SurvivalGuide", &["SurvivalGuide_"]),
    ("Farming", &["Farming_"]),
    ("IG_UI", &["IGUI_"]),
    ("ContextMenu", &["ContextMenu_"]),
    ("GameSound", &["GameSound_"]),
    ("Sandbox", &["Sandbox_"]),
    ("Tooltip", &["Tooltip_"]),
    ("Challenge", &["Challenge_"]),
    ("MakeUp", &["MakeUp"]),
    ("Stash", &["Stash_"]),
    ("Recorded_Media", &["RM_"]),
    ("SurvivorNames", &["SurvivorName_", "SurvivorSurname_"]),
    ("Attributes", &["Attributes_"]),
    ("Fluids", &["Fluid_"]),
    ("Print_Media", &["Print_Media_"]),
    ("Print_Text", &["Print_Text_"]),
    ("Entity", &["EC_"]),
    ("RadioData", &["RD_"]),
    ("BodyParts", &["BODYPART_"]),
    ("MapLabel", &["MapLabel_"]),
    ("Credits", &["credits_"]),
    ("DynamicRadio", &["AEBS_"]),
    ("Recipes", &[]),
    ("RecipeGroups", &[]),
    ("Items", &[]),
    ("ItemName", &[]),
    ("Moveables", &[]),
    ("EvolvedRecipeName", &[]),
];

fn table(key: &str, file: Option<&str>) -> Result<&'static str> {
    let routed = TABLES.iter().find(|(_, prefixes)| prefixes.iter().any(|p| key.starts_with(p)));
    if let Some(&(name, _)) = routed {
        ensure!(file.is_none_or(|f| f == name), "the game reads {key} from {name}.json");
        return Ok(name);
    }
    let file =
        file.with_context(|| format!("{key} has no translation prefix; name its game translation table with `file`"))?;
    let &(name, prefixes) = TABLES
        .iter()
        .find(|(name, _)| *name == file)
        .with_context(|| format!("the game's Translator does not load {file}.json"))?;
    ensure!(prefixes.is_empty(), "{key} has no prefix routed to {name}.json by the game's text lookup");
    Ok(name)
}

// Translator.formatFixer's pattern is %%|%([1-9]); %% is preserved as a pair.
fn format_text(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == '%' {
            match chars.next_if(|c| *c == '%' || ('1'..='9').contains(c)) {
                Some('%') => out.push('%'),
                Some(digit) => {
                    out.push(digit);
                    out.push_str("$s");
                }
                None => {}
            }
        }
    }
    out
}

// The six tables without prefixes have their own public Translator accessors.
fn lookup_key<'a>(table: &str, key: &'a str) -> Result<Cow<'a, str>> {
    match table {
        "ItemName" | "EvolvedRecipeName" => {
            ensure!(key.contains('.'), "{table} requires a full item type containing a dot");
            Ok(key.into())
        }
        "Items" => Ok(key.replace([' ', '-'], "_").into()),
        "Moveables" => Ok(key.replace([' ', '-'], "_").replace('\'', "").replace("\\.", "").into()),
        _ => Ok(key.into()),
    }
}

fn lookup_result(table: &str, key: &str, template: String) -> Result<String> {
    match table {
        "Recipes" | "RecipeGroups" if template.is_empty() => return Ok(key.to_owned()),
        "Recipes" | "RecipeGroups" | "ItemName" | "EvolvedRecipeName" | "Items" | "Moveables" => return Ok(template),
        _ => {}
    }
    // getTextInternal replaces these two literal spellings before getText calls String.formatted().
    let text = if template.contains("<br>") || template.contains("<BR>") {
        template.replace("<br>", "\n").replace("<BR>", "\n")
    } else {
        template
    };
    if !text.contains('%') {
        return Ok(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    let mut needs_argument = false;
    while let Some((literal, token)) = rest.split_once('%') {
        out.push_str(literal);
        if let Some(next) = token.strip_prefix('%') {
            out.push('%');
            rest = next;
        } else if let Some(next) = token.strip_prefix('n') {
            out.push_str(if cfg!(windows) { "\r\n" } else { "\n" });
            rest = next;
        } else if token.starts_with(['s', 'd'])
            || token.as_bytes().first().is_some_and(|b| (b'1'..=b'9').contains(b)) && token[1..].starts_with("$s")
        {
            // With no arguments the game returns the entire template on MissingFormatArgumentException.
            needs_argument = true;
            rest = if token.starts_with(['s', 'd']) { &token[1..] } else { &token[3..] };
        } else {
            bail!("{key}: unsupported Java format in zero-argument getText at %{token}");
        }
    }
    out.push_str(rest);
    Ok(if needs_argument { text } else { out })
}

#[derive(Default)]
pub(super) struct Translations {
    tables: HashMap<PathBuf, HashMap<String, String>>,
    languages: HashMap<String, Vec<String>>,
}

// JSONObject rejects duplicate keys. In particular, do not deserialize into a map
// using serde's default last-write-wins behavior.
fn unique_object<'de, D, T>(deserializer: D) -> std::result::Result<HashMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = HashMap<String, T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> std::result::Result<Self::Value, A::Error> {
            let mut map = HashMap::new();
            while let Some((k, v)) = entries.next_entry::<String, T>()? {
                if map.contains_key(&k) {
                    return Err(A::Error::custom(format!("duplicate key {k}")));
                }
                map.insert(k, v);
            }
            Ok(map)
        }
    }
    deserializer.deserialize_map(Object(std::marker::PhantomData))
}

fn read_object<T: serde::de::DeserializeOwned>(dir: &Path, path: &Path) -> Result<Option<HashMap<String, T>>> {
    let real = match path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(real.starts_with(dir), "{} resolves outside {}", display_path(path), display_path(dir));
    let bytes = std::fs::read(real)?;
    let mut json = serde_json::Deserializer::from_slice(&bytes);
    let map = unique_object(&mut json)?;
    json.end()?;
    Ok(Some(map))
}

fn language_stack(dir: &Path, requested: &str) -> Result<Vec<String>> {
    let mut stack = Vec::new();
    let mut language = requested.to_owned();
    loop {
        ensure!(
            !language.is_empty() && language.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "invalid translation language {language:?}"
        );
        let mut matches = Vec::new();
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            if let Some(name) = e.file_name().to_str()
                && name.eq_ignore_ascii_case(&language)
            {
                matches.push(name.to_owned());
            }
        }
        ensure!(matches.len() < 2, "ambiguous language {language}");
        let Some(name) = matches.pop() else {
            ensure!(
                !stack.is_empty() || language.eq_ignore_ascii_case("EN"),
                "the game has no translations in {language}"
            );
            break;
        };
        if stack.contains(&name) {
            break;
        }
        let path = dir.join(&name).join("language.json");
        let metadata =
            read_object::<serde_json::Value>(dir, &path).with_context(|| format!("read {}", display_path(&path)))?;
        let Some(meta) = metadata else {
            ensure!(!stack.is_empty() || name == "EN", "the game has no language metadata for {name}");
            break;
        };
        ensure!(
            meta.get("version").is_none_or(|v| v.as_i64() == Some(1) || v.as_str() == Some("1"))
                && meta
                    .get("language_name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.chars().any(|c| !c.is_whitespace() && !c.is_control())),
            "unsupported language metadata in {}",
            display_path(&path)
        );
        stack.push(name);
        match meta.get("base") {
            None | Some(serde_json::Value::Null) => break,
            Some(base) if base.as_str() == Some("") => break,
            Some(base) => language = base.as_str().context("language base must be a string")?.to_owned(),
        }
    }
    if !stack.iter().any(|name| name == "EN") {
        stack.push("EN".to_owned());
    }
    stack.reverse();
    Ok(stack)
}

impl Media {
    pub(in crate::facts) fn translation(
        &mut self,
        key: &str,
        language: &str,
        file: Option<&str>,
    ) -> Result<(String, String)> {
        let name = table(key, file)?;
        let entry = lookup_key(name, key)?;
        let media = self.folder()?.canonicalize()?;
        let dir = media.join("lua/shared/Translate").canonicalize()?;
        ensure!(dir.starts_with(&media), "translation directory resolves outside the game's media");
        if !self.translations.languages.contains_key(language) {
            self.translations.languages.insert(language.to_owned(), language_stack(&dir, language)?);
        }
        let mut value = None;
        for lang in &self.translations.languages[language] {
            let label = format!("{lang}/{name}.json");
            let path = dir.join(&label);
            let values = match self.translations.tables.entry(path) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let map = read_object(&dir, e.key()).with_context(|| format!("read {}", display_path(e.key())))?;
                    e.insert(map.unwrap_or_default())
                }
            };
            if let Some(text) = values.get(entry.as_ref())
                && (value.is_none() || !text.is_empty())
            {
                value = Some((format_text(text), label));
            }
        }
        match value {
            Some((template, label)) => Ok((lookup_result(name, key, template)?, label)),
            None => bail!("{language}/{name}.json and its fallback languages have no translation {key}"),
        }
    }
}
