use super::*;
use crate::game_api::Loader;
use std::borrow::Cow;
pub(in crate::facts) mod lifecycle;
mod parameters;
use parameters::Parameters;

// ---- Scripts ----

/// A script block as the game's `ScriptParser.Block` holds it: its type and id (`item Axe`), its values (each
/// `key = value`, untrimmed) and its blocks.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Block {
    pub kind: String,
    pub id: Option<String>,
    pub values: Vec<String>,
    pub children: Vec<Block>,
}

/// Java's `lastIndexOf(pattern, from)` over UTF-16 units: the last place at or before `from` the pattern starts, or -1.
fn last_index_of(text: &[u16], pattern: [u16; 2], from: isize) -> isize {
    let mut at = from.min(text.len() as isize - 2);
    while at >= 0 {
        let i = at as usize;
        if text[i] == pattern[0] && text[i + 1] == pattern[1] {
            return at;
        }
        at -= 1;
    }
    -1
}

/// A script with its `/* */` comments taken out, nested ones whole, as `ScriptParser.stripComments` does: from the
/// last `*/` back to the `/*` that opens it.
pub(super) fn strip_comments(text: &str) -> Vec<u16> {
    let (open, close) = ([u16::from(b'/'), u16::from(b'*')], [u16::from(b'*'), u16::from(b'/')]);
    let mut s: Vec<u16> = text.encode_utf16().collect();
    let mut end = last_index_of(&s, close, s.len() as isize);
    while end != -1 {
        let mut start = last_index_of(&s, open, end - 1);
        if start == -1 {
            break;
        }
        let mut inner = last_index_of(&s, close, end - 1);
        while inner > start {
            let opened = start;
            start = last_index_of(&s, open, start - 2);
            if start == -1 {
                break;
            }
            inner = last_index_of(&s, close, opened - 2);
        }
        if start == -1 {
            break;
        }
        s.drain(start as usize..(end + 2) as usize);
        end = last_index_of(&s, close, start);
    }
    s
}

/// `ScriptParser.readBlock`: a `{` opens a block named by the text since the last `{`, `}` or `,`; a `,` ends a value;
/// a `}` ends this block. Text after a block's last `,` is no value (the game drops it), and the character right after
/// a block's `}` is passed over.
pub(super) fn read_block(text: &[u16], start: usize, block: &mut Block) -> usize {
    let (mut last, mut i) = (start, start);
    while i < text.len() {
        match text[i] {
            c if c == u16::from(b'{') => {
                let header = String::from_utf16_lossy(&text[last..i]);
                // Java Pattern's default `\s+` includes the vertical tab.
                let mut words = java_trim(&header)
                    .split(|c: char| c.is_ascii_whitespace() || c == '\x0b')
                    .filter(|s| !s.is_empty());
                let mut child = Block {
                    kind: words.next().unwrap_or("").to_string(),
                    id: words.next().map(String::from),
                    ..Block::default()
                };
                i = read_block(text, i + 1, &mut child);
                last = i;
                block.children.push(child);
            }
            c if c == u16::from(b'}') => return i + 1,
            c if c == u16::from(b',') => {
                block.values.push(String::from_utf16_lossy(&text[last..i]));
                last = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    i
}

#[cfg(test)]
pub(super) fn parse_script(text: &str) -> Block {
    let mut root = Block::default();
    read_block(&text.encode_utf16().collect::<Vec<_>>(), 0, &mut root);
    root
}

fn java_trim(s: &str) -> &str {
    s.trim_matches(|c| c <= ' ')
}

/// ScriptManager and ScriptModule each tokenize one level before the individual object loader runs.
pub(super) fn tokens(text: &str, mut visit: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let mut tail = text;
    let bytes = text.as_bytes();
    let last_close = memchr::memrchr(b'}', bytes);
    while last_close.is_some_and(|pos| pos > text.len() - tail.len()) {
        let mut depth = 0usize;
        let mut end = None;
        // The game starts both indexOf searches at offset 1 of a new token.
        // When both return -1 inside a token, it counts a close and restarts
        // at offset 0. Repeating a full sweep cannot reduce the starting depth:
        // the first sweep left at least two opens and only skipped byte zero.
        for skip in [1, 0] {
            for pos in memchr::memchr2_iter(b'{', b'}', &tail.as_bytes()[skip..]) {
                if tail.as_bytes()[skip + pos] == b'{' {
                    depth += 1;
                    if depth > 128 {
                        bail!("more than 128 nested script blocks");
                    }
                } else {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = Some(skip + pos + 1);
                        break;
                    }
                }
            }
            if end.is_some() || depth <= 1 {
                break;
            }
            depth -= 1;
        }
        let end = end.context("unbalanced game script token: ScriptParser.parseTokens cannot make progress")?;
        visit(java_trim(&tail[..end]))?;
        tail = &tail[end..];
    }
    if !java_trim(tail).is_empty() {
        visit(java_trim(tail))?;
    }
    Ok(())
}

fn header_name<'a>(header: &'a str, kind: &str) -> Cow<'a, str> {
    // CreateFromToken and ScriptBucket obtain the name before either brace.
    let rest = header[kind.len()..].split('}').next().unwrap_or_default();
    if rest.contains(kind) {
        Cow::Owned(java_trim(&rest.replace(kind, "")).to_string())
    } else {
        Cow::Borrowed(java_trim(rest))
    }
}

type Objects = HashMap<String, Vec<Definition>>;

#[derive(Default)]
pub(super) struct Scripts {
    modules: HashMap<String, HashMap<String, Objects>>,
    loaded: bool,
    parameters: Parameters,
}

struct Definition {
    path: PathBuf,
    ordinal: usize,
    body: String,
}

impl Scripts {
    pub(super) fn read_parameters(&mut self, loader: &mut Loader) -> Result<()> {
        self.parameters = Parameters::read(loader)?;
        Ok(())
    }

    fn collect(&mut self, file: &Path, text: &str) -> Result<()> {
        let normalized;
        let text = if text.contains('\r') {
            normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            &normalized
        } else {
            text
        };
        let stripped;
        let text = if text.contains("*/") {
            stripped = String::from_utf16(&strip_comments(text))?;
            &stripped
        } else {
            text
        };
        let mut ordinal = 0;
        tokens(text, |token| {
            if !token.starts_with("module") {
                return Ok(());
            }
            let (header, rest) = token.split_once('{').context("module token has no opening brace")?;
            let name = header_name(header, "module");
            let Some(kinds) = self.modules.get_mut(name.as_ref()) else { return Ok(()) };
            let (module, _) = rest.rsplit_once('}').context("unclosed module in game script")?;
            tokens(java_trim(module), |token| {
                ordinal += 1;
                let Some((header, rest)) = token.split_once('{') else { return Ok(()) };
                let header = java_trim(header);
                let kind = header.split([' ', '\t']).next().unwrap_or("");
                let Some(objects) = kinds.get_mut(kind) else { return Ok(()) };
                let id = header_name(header, kind);
                if let Some(defs) = objects.get_mut(id.as_ref()) {
                    let (body, _) = rest.rsplit_once('}').context("unclosed object in game script")?;
                    defs.push(Definition { path: file.to_owned(), ordinal, body: body.to_owned() });
                }
                Ok(())
            })
        })
    }

    fn load(&mut self, dir: &Path) -> Result<()> {
        let mut names = std::collections::HashSet::new();
        let base = std::path::absolute(dir)?;
        let mut stack = vec![base.clone()];
        while let Some(folder) = stack.pop() {
            if folder.to_string_lossy().contains("tempNotWorking") {
                continue;
            }
            for entry in std::fs::read_dir(&folder).with_context(|| format!("read {}", display_path(&folder)))? {
                let entry = entry?;
                let path = entry.path();
                let ty = entry.file_type()?;
                if ty.is_symlink() {
                    bail!("unsupported symbolic link in the game's scripts: {}", display_path(&path));
                }
                if ty.is_dir() {
                    stack.push(path);
                } else if entry
                    .file_name()
                    .as_encoded_bytes()
                    .last_chunk::<4>()
                    .is_some_and(|e| e.eq_ignore_ascii_case(b".txt"))
                {
                    if !ty.is_file() {
                        bail!("script path is not a regular file: {}", display_path(&path));
                    }
                    let file = path.strip_prefix(&base)?;
                    let relative = file.to_str().context("script filename is not UTF-8")?;
                    if !relative.is_ascii() {
                        bail!("cannot verify case-insensitive non-ASCII script path {}", display_path(file));
                    }
                    let name = relative.to_ascii_lowercase();
                    if !names.insert(name.clone()) {
                        bail!("ambiguous case-insensitive script path {}", display_path(file));
                    }
                    if name.contains(".tmx") {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path)
                        .with_context(|| format!("read UTF-8 script {}", display_path(&path)))?;
                    self.collect(file, &text).with_context(|| format!("parse script {}", display_path(file)))?;
                }
            }
        }
        self.loaded = true;
        Ok(())
    }

    pub(super) fn register(&mut self, script: &str, kind: &str) {
        if let Some((module, id)) = script.split_once('.') {
            self.modules
                .entry(module.into())
                .or_default()
                .entry(kind.into())
                .or_default()
                .entry(id.into())
                .or_default();
        }
    }
}

impl Media {
    pub(in crate::facts) fn request_scripts(
        &mut self,
        values: &[crate::facts::ValueSpec],
        loader: &mut Loader,
    ) -> Result<()> {
        for v in values {
            if let Some(script) = &v.script {
                self.scripts.register(script, v.block.as_deref().unwrap_or("item"));
            }
        }
        if self.scripts.modules.values().any(|kinds| kinds.contains_key("item")) {
            self.scripts.read_parameters(loader)?;
        }
        Ok(())
    }

    pub(in crate::facts) fn script_value(
        &mut self,
        script: &str,
        kind: &str,
        key: &str,
        as_type: Option<&str>,
    ) -> Result<String> {
        let (module, id) = script.split_once('.').with_context(|| format!("{script} is not Module.name"))?;
        if !self.scripts.loaded {
            let dir = self.folder()?.join("scripts");
            if dir.symlink_metadata()?.is_symlink() {
                bail!("unsupported symbolic link for the game's scripts folder");
            }
            self.scripts.load(&dir)?;
        }
        let defs = self
            .scripts
            .modules
            .get(module)
            .and_then(|kinds| kinds.get(kind))
            .and_then(|ids| ids.get(id))
            .map_or(&[][..], Vec::as_slice);
        let def = match defs {
            [one] => one,
            [] => bail!("the game's scripts have no {kind} {script}"),
            many => {
                let mut places: Vec<_> =
                    many.iter().map(|d| format!("{} (block {})", display_path(&d.path), d.ordinal)).collect();
                places.sort();
                bail!(
                    "{kind} {script} is defined in {} places: {}; its loader combines their bodies",
                    places.len(),
                    places.join(", ")
                );
            }
        };
        let result = match kind {
            "item" => item(&def.body, key, as_type, &self.scripts.parameters),
            "evolvedrecipe" => evolved_recipe(&def.body, key, as_type),
            _ => bail!("unsupported script loader for {kind} {script}: cannot verify its scalar values"),
        };
        result.with_context(|| format!("{kind} {script} ({}) key {key}", display_path(&def.path)))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Scalar {
    Float,
    NonnegativeFloat,
    Int,
    Bool,
    Text,
}

impl Scalar {
    fn literal(self, raw: &str, as_type: Option<&str>) -> Result<String> {
        use Scalar::*;
        let (value, ty) = match self {
            Float | NonnegativeFloat => {
                // Accept the decimal subset shared by Java and Rust. Refuse nonfinite and Java-only spellings.
                if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit() || b"+-.Ee".contains(&b)) {
                    bail!("unsupported Java float {raw:?}");
                }
                let mut f: f32 = raw.parse().with_context(|| format!("invalid float {raw:?}"))?;
                if !f.is_finite() {
                    bail!("non-finite float {raw:?}");
                }
                if matches!(self, NonnegativeFloat) && f < 0.0 {
                    f = 0.0;
                }
                let widened = crate::facts::game_float(f);
                if as_type.is_none_or(|ty| ty == "number") {
                    return Ok(crate::facts::lua_number(widened));
                }
                (widened.to_string(), "number")
            }
            Int => (raw.parse::<i32>().with_context(|| format!("invalid Java integer {raw:?}"))?.to_string(), "number"),
            Bool => (raw.eq_ignore_ascii_case("true").to_string(), "boolean"),
            Text => (raw.to_owned(), "string"),
        };
        crate::facts::typed(&value, as_type.or(Some(ty)))
    }
}

fn item(body: &str, key: &str, as_type: Option<&str>, parameters: &Parameters) -> Result<String> {
    let mut block = Block::default();
    read_block(&body.encode_utf16().collect::<Vec<_>>(), 0, &mut block);
    let (component, wanted) = match key.split_once('/') {
        Some((step, k)) => (Some(step), k),
        None => (None, key),
    };
    let mut value = None;
    let mut moveable = false;
    for raw in &block.values {
        if java_trim(raw).is_empty() {
            continue;
        }
        let (k, v) = item_assignment(raw)?;
        if k.eq_ignore_ascii_case("itemtype") {
            moveable = v.eq_ignore_ascii_case("base:moveable") || v.eq_ignore_ascii_case("moveable");
        }
        validate_item_param(k, v, parameters).with_context(|| format!("cannot verify Item.Load for {k} = {v}"))?;
        if component.is_none() && k.eq_ignore_ascii_case(wanted) {
            value = Some(v);
        }
    }
    if component.is_none() && wanted.eq_ignore_ascii_case("weight") && moveable {
        bail!("InstanceItem obtains moveable weight from the world sprite");
    }
    for child in block.children.iter().filter(|b| b.kind.eq_ignore_ascii_case("component")) {
        validate_component(child, parameters)?;
    }
    let scalar = if let Some(step) = component {
        let Some((kind, id)) = step.split_once(' ') else { bail!("unsupported item block {step}") };
        let mut children =
            block.children.iter().filter(|b| b.kind.eq_ignore_ascii_case(kind) && b.id.as_deref() == Some(id));
        let child = children.next().with_context(|| format!("has no block {step}"))?;
        if children.next().is_some() {
            bail!("multiple component blocks {step}: cannot verify a single value");
        }
        if !kind.eq_ignore_ascii_case("component") || id != "FluidContainer" || !wanted.eq_ignore_ascii_case("Capacity")
        {
            bail!("unsupported item component scalar {key}");
        }
        for raw in &child.values {
            if !raw.contains('=') {
                continue;
            }
            let (k, v) = item_assignment(raw)?;
            if k.eq_ignore_ascii_case(wanted) {
                value = Some(v);
            }
        }
        let raw = value.with_context(|| format!("has no {key}"))?;
        let capacity: f32 = raw.parse()?;
        let min = parameters
            .minimum_capacity
            .context("unsupported FluidUtil.getMinContainerCapacity: expected a constant float getter")?;
        // FluidContainerScript.OnScriptsLoaded calls max(capacity, FluidUtil.getMinContainerCapacity()).
        return Scalar::Float.literal(&capacity.max(min).to_string(), as_type);
    } else {
        let _ = value.with_context(|| format!("has no {key}"))?;
        item_scalar(parameters,wanted).with_context(||format!("{key} is not a verified scalar Item.DoParam assignment; collection or transformed values cannot be read as one scalar"))?
    };
    scalar.literal(value.with_context(|| format!("has no {key}"))?, as_type)
}

fn validate_component(child: &Block, parameters: &Parameters) -> Result<()> {
    if child.id.as_deref() == Some("Durability") {
        for raw in &child.values {
            if !raw.contains('=') {
                continue;
            }
            let (key, v) = item_assignment(raw)?;
            if key.eq_ignore_ascii_case("MaxHitPoints") {
                Scalar::Float.literal(v, None)?;
            }
            if key.eq_ignore_ascii_case("Material") && !parameters.materials.contains(v) {
                bail!("Durability has no MaterialType {v:?}");
            }
        }
        return Ok(());
    }
    if child.id.as_deref() == Some("ContextMenuConfig") {
        for entry in child.children.iter().filter(|e| e.kind.eq_ignore_ascii_case("contextEntry")) {
            for raw in &entry.values {
                if let Some((k, v)) = raw.split_once('=')
                    && java_trim(k).eq_ignore_ascii_case("time")
                {
                    java_trim(v).parse::<i32>()?;
                }
            }
        }
        return Ok(());
    }

    if child.id.as_deref() != Some("FluidContainer") {
        bail!("cannot verify the loader for item component {:?}", child.id);
    }
    for raw in &child.values {
        if !raw.contains('=') {
            continue;
        }
        let (key, value) = item_assignment(raw)?;
        match key.to_ascii_lowercase().as_str() {
            "capacity" | "initialpercent" | "initialpercentmin" | "initialpercentmax" | "rainfactor"
            | "transferrate" => {
                Scalar::Float.literal(value, None)?;
            }
            // FluidContainerScript ignores other keys after splitting each assignment.
            _ => {}
        }
    }
    for fluids in &child.children {
        if !fluids.kind.eq_ignore_ascii_case("fluids") || !fluids.children.is_empty() {
            bail!("unsupported FluidContainer child {}", fluids.kind);
        }
        for raw in &fluids.values {
            let Some((key, value)) = raw.split_once('=') else { continue };
            if !java_trim(key).eq_ignore_ascii_case("fluid") {
                continue;
            }
            let mut parts = java_trim(value).trim_end_matches(':').split(':');
            if parts.next().is_none_or(str::is_empty) {
                bail!("empty fluid type");
            }
            for f in parts {
                Scalar::Float.literal(f, None)?;
            }
        }
    }
    Ok(())
}

/// Validate the rest of the same object as well: an exception in a different assignment
/// stops Item.Load. Complex branches are accepted only when their input shape is known.
fn validate_item_param(key: &str, value: &str, parameters: &Parameters) -> Result<()> {
    if !key.is_ascii() {
        bail!("unsupported non-ASCII item parameter name");
    }
    let key = key.to_ascii_lowercase();
    if matches!(key.as_str(), "enabled" | "debugonly" | "obsolete") {
        bail!("conditionally loaded item");
    }
    if let Some(scalar) = parameters.inputs.get(&key) {
        if matches!(scalar, Scalar::Float | Scalar::NonnegativeFloat | Scalar::Int) {
            scalar.literal(value, None)?;
        }
        return Ok(());
    }
    match key.as_str() {
        "itemtype" | "bodylocation" | "canbeequipped" | "categories" | "tags" | "ammotype" | "otherhandrequire"
        | "book_subject" | "magazine_subject" => {
            for id in value.trim_end_matches(';').split(';') {
                let id = java_trim(id);
                let (ns, path) = id.split_once(':').unwrap_or(("base", id));
                if ns.is_empty() || path.is_empty() {
                    bail!("empty resource namespace or path");
                }
            }
        }
        "icon" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {}
        "evolvedrecipe" => {
            for recipe in value.trim_end_matches(';').split(';') {
                if let Some((name, amount)) = recipe.split_once(':') {
                    if name.is_empty() {
                        bail!("missing evolved recipe name");
                    }
                    amount.split('|').next().unwrap_or("").parse::<i32>()?;
                }
            }
        }
        "acceptmediatype" => {
            value.parse::<i8>()?;
        }
        "soundparameter" if value.split_ascii_whitespace().count() >= 2 => {}
        "replaceonuseon" if !value.contains('-') || value.trim_end_matches('-').split('-').count() >= 2 => {}
        "unhappychange" | "boredomchange" | "stresschange" | "capacity" => {
            value.parse::<i32>()?;
        }
        "bitedefense" => {
            Scalar::Float.literal(value, None)?;
        }
        "muzzleflashmodelkey"
        | "keepondeplete"
        | "vehiclepartmodel"
        | "clothingitemextra"
        | "clothingitemextraoption"
        | "worldstaticmodelsbyindex"
        | "weaponspritesbyindex"
        | "staticmodelsbyindex"
        | "guntype"
        | "mounton"
        | "requireinhandorinventory"
        | "attachmentsprovided"
        | "replaceoncooked"
        | "firemodepossibilities"
        | "evolvedrecipename"
        | "modelweaponpart"
        | "replacetypes"
        | "soundmap"
        | "bloodlocation"
        | "iconsfortexture"
        | "learnedrecipes"
        | "canhaveholes"
        | "impactsound"
        | "hitsound"
        | "dropsound"
        | "equipsound"
        | "unequipsound"
        | "researchablerecipes" => {}
        key if !parameters.known.contains(key) => {} // DoParam stores unknown keys in defaultModData.
        _ => bail!("unsupported Item.DoParam branch; cannot verify this item's scalar values"),
    }
    Ok(())
}

fn item_assignment(raw: &str) -> Result<(&str, &str)> {
    // Java split("=") discards trailing empty fields before Item.Load indexes element 1.
    let (key, rest) = raw
        .trim_end_matches('=')
        .split_once('=')
        .with_context(|| format!("Item.Load cannot split {raw:?} into a key and value"))?;
    Ok((java_trim(key), java_trim(rest.split('=').next().unwrap_or(""))))
}

fn evolved_recipe(body: &str, wanted: &str, as_type: Option<&str>) -> Result<String> {
    if body.contains(['{', '}']) {
        bail!("nested braces in EvolvedRecipe.Load are unsupported");
    }
    let mut found = None;
    for (key, raw) in body.split(',').filter_map(|v| v.split_once('=')) {
        let (key, value) = (java_trim(key), java_trim(raw));
        if key.eq_ignore_ascii_case("enabled") || key.eq_ignore_ascii_case("debugOnly") {
            bail!("conditionally loaded evolved recipe is unsupported");
        }
        match key {
            "MinimumWater" => {
                Scalar::Float.literal(value, None)?;
            }
            "MaxItems" => {
                value.parse::<i32>()?;
            }
            _ => {}
        }
        if key == wanted {
            found = Some(value);
        }
    }
    let value = found.with_context(|| format!("has no {wanted}"))?;
    let scalar = match wanted {
        "BaseItem" | "ResultItem" | "Template" => Scalar::Text,
        "MaxItems" => Scalar::Int,
        "MinimumWater" => Scalar::Float,
        "AddIngredientIfCooked" | "CanAddSpicesEmpty" | "IsHidden" | "AllowFrozenItem" => Scalar::Bool,
        "Cookable" => return Scalar::Bool.literal("true", as_type),
        _ => bail!("unsupported scalar in EvolvedRecipe.Load: {wanted}"),
    };
    scalar.literal(value, as_type)
}

fn item_scalar(parameters: &Parameters, key: &str) -> Option<Scalar> {
    parameters.scalars.get(&key.to_ascii_lowercase()).copied()
}
