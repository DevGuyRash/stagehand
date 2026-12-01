//! Readers for game data selected by file facts. XML paths select text from the resolved PZXmlUtil DOM.

use crate::display_path;
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(super) const ANIM_NODE_WATCHES: &[&str] = &[
    super::ANIM_NODE_BINDING,
    "zombie.util.PZXmlUtil.parse",
    "zombie.core.skinnedmodel.advancedanimation.AnimNode.<init>",
    "zombie.core.skinnedmodel.advancedanimation.AnimNode.Parse",
    "zombie.core.skinnedmodel.advancedanimation.AnimNode.<clinit>",
    "zombie.core.skinnedmodel.advancedanimation.AnimEvent.<init>",
    "zombie.core.skinnedmodel.advancedanimation.AnimEventSetVariable.<init>",
    "zombie.core.skinnedmodel.advancedanimation.AnimEventFlagWhileAlive.<init>",
    "zombie.core.skinnedmodel.advancedanimation.AnimCondition.parse",
    "zombie.core.skinnedmodel.advancedanimation.AnimCondition.<init>",
    "zombie.core.skinnedmodel.advancedanimation.AnimCondition.parseValue",
    "zombie.core.skinnedmodel.advancedanimation.AnimCondition.isTypeString",
    "zombie.core.skinnedmodel.advancedanimation.Anim2DBlendPicker.SetPickTriangles",
    "zombie.core.skinnedmodel.advancedanimation.Anim2DBlendPicker.BuildHull",
    "zombie.core.skinnedmodel.advancedanimation.Anim2DBlendPicker$Edge.<init>",
    "zombie.core.skinnedmodel.advancedanimation.Anim2DBlendPicker$HullComparer.compare",
    "zombie.core.skinnedmodel.advancedanimation.AnimationVariableReference.fromRawVariableName",
    "zombie.core.skinnedmodel.advancedanimation.AnimationVariableReference.parse",
    "zombie.util.list.PZArrayUtil.forEachReplace",
    "zombie.util.StringUtils.tryParseFloat",
    "zombie.util.StringUtils.tryParseBoolean",
    "zombie.util.StringUtils.isValidVariableName",
];
pub(super) const ANIM_DEFAULTS_WATCHES: &[&str] =
    &["zombie.core.skinnedmodel.advancedanimation.AdvancedAnimator.LoadDefaults"];

pub(super) const NUMBER_WATCHES: &[&str] = &[
    "zombie.Lua.KahluaNumberConverter.install",
    "zombie.Lua.KahluaNumberConverter$NumberToLuaConverter.fromJavaToLua",
    "zombie.core.BoxedStaticValues.toDouble",
    "zombie.core.BoxedStaticValues.<clinit>",
];

pub(super) const XML_WATCHES: &[&str] = &[
    "zombie.util.PZXmlUtil.<clinit>",
    "zombie.util.PZXmlUtil.parseXml",
    "zombie.util.PZXmlUtil.parseXmlInternal",
    "zombie.util.PZXmlUtil.includeAnotherFile",
    "zombie.util.PZXmlUtil.resolve",
    "zombie.util.PZXmlUtil.createNewDocument",
    "zombie.util.PZXmlUtil.isTextOnly",
    "zombie.util.PZXmlUtil$TagTable.*",
    "zombie.util.PZXmlUtil$NamedTagEntry.getUniqueKey",
    "zombie.util.PZXmlUtil$NamedTags.*",
    "zombie.util.StringUtils.isNullOrEmpty",
    "zombie.util.StringUtils.isNullOrWhitespace",
    "zombie.util.StringUtils.isWhitespace",
    "zombie.ZomboidFileSystem.init",
    "zombie.ZomboidFileSystem.searchFolders",
    "zombie.ZomboidFileSystem.resolveRelativePath",
    "zombie.ZomboidFileSystem.getRelativeFile",
    "zombie.ZomboidFileSystem.resolveFileOrGUID",
    "zombie.ZomboidFileSystem.isValidFilePathGuid",
    "zombie.ZomboidFileSystem.getFilePathFromGuid",
    "zombie.ZomboidFileSystem.loadFileGuidTable",
    "zombie.FileGuidTable.<init>",
    "zombie.FileGuidTable.setModID",
    "zombie.FileGuidTable.loaded",
    "zombie.FileGuidTable.getFilePathFromGuid",
];

/// How deep `x_extends` and `x_include` may chain before the chain is taken for a cycle.
const CHAIN: usize = 64;

mod bindings;
pub(super) use bindings::{animator_defaults_file, animset_node_file};

mod translations;
pub(super) use translations::TRANSLATION_WATCHES;

/// The game's `media` folder, and what has been read from it.
pub(super) struct Media {
    dir: PathBuf,
    xml: Xml,
    scripts: scripts::Scripts,
    translations: translations::Translations,
}

impl Media {
    /// The `media` folder beside the game's jar.
    pub(super) fn beside(jar: &Path) -> Media {
        let dir = jar.parent().unwrap_or(Path::new(".")).join("media");
        Media { dir, xml: Xml::default(), scripts: Default::default(), translations: Default::default() }
    }

    fn folder(&self) -> Result<&Path> {
        if !self.dir.is_dir() {
            bail!("the install has no media folder at {}", display_path(&self.dir));
        }
        Ok(&self.dir)
    }
}

// ---- XML ----

#[derive(Default)]
struct Xml {
    bindings: Option<bindings::Bindings>,
    validated: Option<std::rc::Rc<Element>>,
    guids: Option<HashMap<String, PathBuf>>,
    directories: HashMap<PathBuf, HashMap<String, Option<std::ffi::OsString>>>,
    // Contiguous facts from one file and sibling files with a shared parent reuse their DOMs.
    resolved: HashMap<usize, (PathBuf, std::rc::Rc<Element>)>,
}

/// Java Character.isWhitespace excludes non-breaking spaces and NEL.
fn java_blank(text: &str) -> bool {
    text.chars().all(|c| {
        (c.is_whitespace() && !matches!(c, '\u{85}' | '\u{a0}' | '\u{2007}' | '\u{202f}'))
            || ('\u{1c}'..='\u{1f}').contains(&c)
    })
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Node {
    Element(Element),
    Text(String),
    /// A comment or a processing instruction: kept, since it makes its element more than text, and never merged.
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Element {
    pub tag: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Element {
    /// An attribute's value, "" where it has none (as the DOM's `getAttribute` gives).
    fn attribute(&self, name: &str) -> &str {
        self.attributes.iter().find(|(n, _)| n == name).map_or("", |(_, v)| v)
    }

    fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|c| match c {
            Node::Element(e) => Some(e),
            _ => None,
        })
    }

    /// Whether its children are all text, and none of it blank: the game then takes it whole (`isTextOnly`).
    fn text_only(&self) -> bool {
        !self.children.is_empty() && self.children.iter().all(|c| matches!(c, Node::Text(t) if !java_blank(t)))
    }

    /// Its DOM text, including significant whitespace: a value. An element that holds elements is no value.
    fn value(&self) -> Result<String> {
        let mut text = String::new();
        for c in &self.children {
            match c {
                Node::Text(t) => text.push_str(t),
                Node::Element(e) => bail!("<{}> holds elements (<{}>), not a value", self.tag, e.tag),
                Node::Other => {}
            }
        }
        Ok(text)
    }
}

pub(super) fn parse_xml(text: &str) -> Result<Element> {
    if text.contains("<![CDATA[") {
        bail!("cannot resolve CDATA with the game's DOM text-node boundaries");
    }
    if let Some(declaration) =
        text.trim_start_matches('\u{feff}').strip_prefix("<?xml").filter(|s| s.starts_with(char::is_whitespace))
    {
        let header = declaration.split("?>").next().unwrap_or_default();
        let version = header.split(['\'', '"']).nth(1).unwrap_or_default();
        if version != "1.0" {
            bail!("unsupported XML version {version:?}");
        }
        if let Some((_, encoding)) = header.split_once("encoding") {
            let encoding = encoding.trim_start().strip_prefix('=').unwrap_or_default().trim();
            let label = encoding.split(['\'', '"']).nth(1).unwrap_or_default();
            if !label.eq_ignore_ascii_case("utf-8") {
                bail!("unsupported declared XML encoding {label:?}");
            }
        }
    }
    let document = roxmltree::Document::parse(text)?;
    if document.descendants().any(|node| {
        node.is_element()
            && (node.tag_name().namespace().is_some() || node.attributes().any(|a| a.namespace().is_some()))
    }) {
        bail!("cannot resolve XML namespaces with the game's literal qualified names");
    }
    fn convert(node: roxmltree::Node) -> Element {
        Element {
            tag: node.tag_name().name().to_string(),
            attributes: node.attributes().map(|a| (a.name().to_string(), a.value().to_string())).collect(),
            children: node
                .children()
                .map(|c| {
                    if c.is_element() {
                        Node::Element(convert(c))
                    } else if c.is_text() {
                        Node::Text(c.text().unwrap_or("").to_string())
                    } else {
                        Node::Other
                    }
                })
                .collect(),
        }
    }
    Ok(convert(document.root_element()))
}

/// One child element of an element, as the game's `TagTable` keeps it: its tag, its `x_name` ("" without one), how
/// many elements of its tag came before it in its own element, and itself.
struct Entry {
    tag: String,
    name: String,
    index: usize,
    element: Element,
}

/// An element's child elements in order, and for each tag the entries by key: the `x_name`, or `node_<index>` where it
/// is blank (`NamedTagEntry.getUniqueKey`).
#[derive(Default)]
struct TagTable {
    entries: Vec<Entry>,
    keys: HashMap<String, HashMap<String, usize>>,
}

impl TagTable {
    fn of(element: &Element) -> TagTable {
        let mut table = TagTable::default();
        for e in element.elements() {
            // The index counts the keys of its tag so far, as `getTagIndex` counts them.
            let index = table.keys.get(&e.tag).map_or(0, HashMap::len);
            let name = e.attribute("x_name").to_string();
            table.add(Entry { tag: e.tag.clone(), name, index, element: e.clone() });
        }
        table
    }

    fn add(&mut self, entry: Entry) {
        let key = if java_blank(&entry.name) { format!("node_{}", entry.index) } else { entry.name.clone() };
        self.keys.entry(entry.tag.clone()).or_default().insert(key, self.entries.len());
        self.entries.push(entry);
    }

    /// The entry an entry of another table resolves against: by `x_name`, or without one, the entry of its tag at
    /// its index, named or not (`getEntry`). Refuse ties that depend on Java HashMap iteration order.
    fn find(&self, entry: &Entry) -> Result<Option<usize>> {
        let Some(keyed) = self.keys.get(&entry.tag) else { return Ok(None) };
        if java_blank(&entry.name) {
            let mut matches = keyed.values().copied().filter(|&i| self.entries[i].index == entry.index);
            let first = matches.next();
            if matches.next().is_some() {
                bail!(
                    "ambiguous XML merge: multiple <{}> entries at index {} after repeated x_name",
                    entry.tag,
                    entry.index
                );
            }
            Ok(first)
        } else {
            Ok(keyed.get(&entry.name).copied())
        }
    }
}

/// `child` laid over `parent`, as `PZXmlUtil.resolve` does it: a child that is only text is taken whole; otherwise
/// the parent's attributes, each replaced or joined by the child's, and the parent's child elements in their order,
/// each resolved with the child's element it matches, then the child's elements that match none.
pub(super) fn resolve(child: &Element, parent: &Element) -> Result<Element> {
    if child.text_only() {
        return Ok(child.clone());
    }
    let mut attributes = parent.attributes.clone();
    for (name, value) in &child.attributes {
        match attributes.iter_mut().find(|(n, _)| n == name) {
            Some(a) => a.1 = value.clone(),
            None => attributes.push((name.clone(), value.clone())),
        }
    }
    let mut table = TagTable::of(parent);
    for entry in TagTable::of(child).entries {
        match table.find(&entry)? {
            Some(i) => table.entries[i].element = resolve(&entry.element, &table.entries[i].element)?,
            None => table.add(entry),
        }
    }
    Ok(Element {
        tag: child.tag.clone(),
        attributes,
        children: table.entries.into_iter().map(|e| Node::Element(e.element)).collect(),
    })
}

impl Media {
    /// The file a reference from `from` names: a GUID in the game's `fileGuidTable.xml`, or a path from `from`'s
    /// folder (`ZomboidFileSystem.resolveRelativePath`).
    fn relative(&mut self, from: &Path, to: &str) -> Result<PathBuf> {
        if !to.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("game-")) {
            return Ok(from.parent().unwrap_or(Path::new("")).join(to));
        }
        if self.xml.guids.is_none() {
            let mut guids = HashMap::new();
            let table = self.folder()?.join("fileGuidTable.xml");
            if table.is_file() {
                let table = self.xml_path(&table)?;
                let text = std::fs::read_to_string(&table).with_context(|| format!("read {}", display_path(&table)))?;
                let root = parse_xml(&text).with_context(|| format!("read {}", display_path(&table)))?;
                let install = self.dir.parent().unwrap_or(Path::new("."));
                for files in root.elements().filter(|e| e.tag == "files") {
                    let field = |name: &str| files.elements().find(|e| e.tag == name).and_then(|e| e.value().ok());
                    if let (Some(path), Some(guid)) = (field("path"), field("guid")) {
                        guids.insert(format!("game-{}", guid.to_ascii_lowercase()), install.join(path));
                    }
                }
            }
            self.xml.guids = Some(guids);
        }
        if let Some(path) = self.xml.guids.as_ref().and_then(|g| g.get(&to.to_ascii_lowercase())) {
            return Ok(path.clone());
        }
        Ok(from.parent().unwrap_or(Path::new("")).join(to))
    }

    /// Index each visited directory once. The game's activeFileMap is keyed by the lowercased relative path.
    fn xml_path(&mut self, path: &Path) -> Result<PathBuf> {
        let relative = path
            .strip_prefix(&self.dir)
            .with_context(|| format!("{} is outside the game media folder", display_path(path)))?;
        let mut clean = PathBuf::new();
        for part in relative.components() {
            match part {
                std::path::Component::Normal(name) => clean.push(name),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir if clean.pop() => {}
                _ => bail!("{} escapes the game media folder", display_path(path)),
            }
        }
        let mut at = self.dir.clone();
        for name in &clean {
            if !self.xml.directories.contains_key(&at) {
                let mut names = HashMap::new();
                for entry in std::fs::read_dir(&at).with_context(|| format!("read directory {}", display_path(&at)))? {
                    let name = entry?.file_name();
                    if let Some(key) = name.to_str() {
                        names.entry(key.to_lowercase()).and_modify(|v| *v = None).or_insert(Some(name));
                    }
                }
                self.xml.directories.insert(at.clone(), names);
            }
            let wanted = name.to_str().context("non-Unicode XML path")?.to_lowercase();
            let actual = self.xml.directories[&at]
                .get(&wanted)
                .with_context(|| format!("no {wanted} in {}", display_path(&at)))?
                .as_ref()
                .with_context(|| format!("case-insensitive XML path {wanted} is ambiguous in {}", display_path(&at)))?;
            at.push(actual);
            if at.is_symlink() {
                bail!("cannot follow symlink in XML path {}", display_path(&at));
            }
        }
        Ok(at)
    }

    /// An XML file as the game reads it (`PZXmlUtil.parseXml`): its `x_include`'s elements put before its own, then
    /// laid over what its `x_extends` names, each read the same way.
    fn read_xml(&mut self, path: &Path, depth: usize) -> Result<std::rc::Rc<Element>> {
        if depth > CHAIN {
            bail!("{}: x_extends and x_include go {CHAIN} files deep (a cycle?)", display_path(path));
        }
        let path = self.xml_path(path)?;
        if let Some((cached, root)) = self.xml.resolved.get(&depth)
            && cached == &path
        {
            return Ok(root.clone());
        }
        let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", display_path(&path)))?;
        let mut element = parse_xml(&text).with_context(|| format!("read {}", display_path(&path)))?;
        let include = element.attribute("x_include").to_string();
        if !include.trim_matches(|c| c <= ' ').is_empty() {
            let file = self.relative(&path, &include)?;
            let included = self.read_xml(&file, depth + 1)?;
            // Only an included file whose root is the same element is taken (`includeAnotherFile`).
            if included.tag == element.tag {
                let mut children: Vec<Node> =
                    included.children.iter().filter(|c| matches!(c, Node::Element(_))).cloned().collect();
                children.append(&mut element.children);
                element.children = children;
            }
        }
        let extends = element.attribute("x_extends").to_string();
        if !extends.trim_matches(|c| c <= ' ').is_empty() {
            let file = self.relative(&path, &extends)?;
            let parent = self.read_xml(&file, depth + 1)?;
            element = resolve(&element, &parent).with_context(|| format!("merge {}", display_path(&path)))?;
        }
        let root = std::rc::Rc::new(element);
        self.xml.resolved.insert(depth, (path, root.clone()));
        Ok(root)
    }

    /// The value at `path` in the game's XML file `file` (from the media folder), as the game reads that file: `path`
    /// names child elements from the root down, `a/b`, each `name`, `name[n]` (the n-th of them, from 0) or
    /// `name[child=text]` (those whose `child` holds that text), and each must come to one element.
    fn xml_root(&mut self, file: &str) -> Result<std::rc::Rc<Element>> {
        if Path::new(file).is_absolute() {
            bail!("XML paths must be relative to the game media folder");
        }
        let full = self.folder()?.join(file);
        self.read_xml(&full, 0)
    }

    #[cfg(test)]
    fn xml_value(&mut self, file: &str, path: &str) -> Result<String> {
        select(self.xml_root(file)?.as_ref(), path)
    }

    pub(super) fn xml_binding_fingerprint(&mut self, loader: &mut crate::game_api::Loader) -> Result<Option<String>> {
        self.xml.bindings = bindings::Bindings::read(loader)?;
        self.xml.bindings.as_ref().map(bindings::Bindings::fingerprint).transpose()
    }

    pub(super) fn xml_literal(&mut self, file: &str, path: &str, kind: Option<&str>) -> Result<String> {
        let root = self.xml_root(file)?;
        let value = if animator_defaults_file(file) {
            bindings::defaults(&root, path, kind)
        } else if animset_node_file(file) {
            let schema = self.xml.bindings.as_ref().context("game has no AnimNode binding")?;
            if self.xml.validated.as_ref().is_none_or(|previous| !std::rc::Rc::ptr_eq(previous, &root)) {
                schema.validate(&root).with_context(|| format!("load {file}"))?;
                self.xml.validated = Some(root.clone());
            }
            schema.literal(&root, path, kind)
        } else {
            bail!("{file}: no verified XML game loader for this file");
        };
        value.with_context(|| format!("{file}: {path}"))
    }
}

#[cfg(test)]
pub(super) fn select(root: &Element, path: &str) -> Result<String> {
    select_node(root, path, |_, _, _| Ok(()))?.value()
}

fn select_node<'a>(
    root: &'a Element,
    path: &str,
    mut order: impl FnMut(&'a Element, &str, &mut Vec<&'a Element>) -> Result<()>,
) -> Result<&'a Element> {
    let mut at = root;
    for segment in path.split('/') {
        let (name, predicate) = match segment.split_once('[') {
            Some((name, rest)) => {
                let inner = rest.strip_suffix(']').with_context(|| format!("{segment} has no closing ]"))?;
                (name, Some(inner))
            }
            None => (segment, None),
        };
        if name.is_empty() {
            bail!("an empty step in the path");
        }
        let mut found: Vec<&Element> = at.elements().filter(|e| e.tag == name).collect();
        match predicate {
            None => {}
            Some(p) => match p.split_once('=') {
                Some((child, text)) => {
                    let mut matches = Vec::new();
                    for element in found {
                        let mut keys = element.elements().filter(|e| e.tag == child);
                        if let Some(key) = keys.next() {
                            if keys.next().is_some() {
                                bail!("{segment}: multiple <{child}> predicate values in <{name}>");
                            }
                            if key.value()? == text {
                                matches.push(element);
                            }
                        }
                    }
                    found = matches;
                }
                None => {
                    if found.len() > 1 && found.iter().any(|e| e.elements().next().is_none()) {
                        bail!("{segment}: repeated scalar <{name}> cannot be identified as an indexed game value");
                    }
                    let n: usize = p.parse().with_context(|| format!("[{p}] is neither an index nor child=text"))?;
                    order(at, name, &mut found)?;
                    found = found.get(n).into_iter().copied().collect();
                }
            },
        }
        at = match found.as_slice() {
            [one] => one,
            [] => bail!("{segment} matches nothing in <{}>", at.tag),
            several => bail!(
                "{segment} matches {} elements in <{}>: choose one with [n] or [child=text]",
                several.len(),
                at.tag
            ),
        };
    }
    Ok(at)
}

mod scripts;
pub(super) use scripts::lifecycle;

pub(super) const SCRIPT_WATCHES: &[&str] = &[
    "zombie.core.IndieFileLoader.getStreamReader",
    "zombie.scripting.ScriptManager.searchFolders",
    "zombie.scripting.ScriptManager.Load",
    "zombie.scripting.ScriptManager.LoadFile",
    "zombie.scripting.ScriptManager.ParseScript",
    "zombie.scripting.ScriptManager.CreateFromToken",
    "zombie.scripting.ScriptParser.stripComments",
    "zombie.scripting.ScriptParser.parseTokens",
    "zombie.scripting.ScriptParser.parse",
    "zombie.scripting.ScriptParser.readBlock",
    "zombie.scripting.ScriptParser$Value.getKey",
    "zombie.scripting.ScriptParser$Value.getValue",
    "zombie.scripting.ScriptManager.addBucketCollection",
    "zombie.scripting.ScriptManager.loadScripts",
    "zombie.scripting.ScriptManager.LoadedAfterLua",
    "zombie.scripting.ScriptManager.PostTileDefinitions",
    "zombie.scripting.ScriptManager.PostWorldDictionaryInit",
    "zombie.scripting.objects.ScriptModule.addBucket",
    "zombie.scripting.ScriptBucketCollection.getAllScripts",
    "zombie.scripting.ScriptBucketCollection.LoadScripts",
    "zombie.scripting.ScriptBucketCollection.PreReloadScripts",
    "zombie.scripting.ScriptBucketCollection.PostLoadScripts",
    "zombie.scripting.ScriptBucketCollection.OnScriptsLoaded",
    "zombie.scripting.ScriptBucketCollection.OnLoadedAfterLua",
    "zombie.scripting.ScriptBucketCollection.OnPostTileDefinitions",
    "zombie.scripting.ScriptBucketCollection.OnPostWorldDictionaryInit",
    "zombie.scripting.objects.ScriptModule.Load",
    "zombie.scripting.objects.ScriptModule.ParseScriptPP",
    "zombie.scripting.objects.ScriptModule.GetTokenType",
    "zombie.scripting.objects.ScriptModule.CreateFromTokenPP",
    "zombie.scripting.ScriptBucket.CreateFromTokenPP",
    "zombie.scripting.ScriptBucket.LoadScripts",
    "zombie.scripting.objects.BaseScriptObject.LoadCommonBlock",
    "zombie.scripting.ScriptType.<clinit>",
    "zombie.scripting.ScriptType.getScriptTag",
];

pub(super) const ITEM_WATCHES: &[&str] = &[
    lifecycle::ITEM,
    "zombie.scripting.objects.Item.Load",
    "zombie.scripting.objects.Item.DoParam",
    "zombie.core.math.PZMath.max",
    "zombie.scripting.objects.Item.addResearchableRecipe",
    "zombie.core.Translator.setDefaultItemEvolvedRecipeName",
    "zombie.core.Translator.getItemEvolvedRecipeName",
    "zombie.core.Translator.getRecipeName",
    "zombie.scripting.objects.ItemType.get",
    "zombie.scripting.objects.ItemTag.get",
    "zombie.scripting.objects.ItemBodyLocation.get",
    "zombie.scripting.objects.WeaponCategory.get",
    "zombie.scripting.objects.AmmoType.get",
    "zombie.scripting.objects.BookSubject.get",
    "zombie.scripting.objects.MagazineSubject.get",
    "zombie.inventory.ItemTags.Init",
    "zombie.scripting.objects.Item.OnScriptsLoaded",
    "zombie.scripting.objects.Item.resolveItemTypes",
    "zombie.scripting.objects.Item.resolveModelScripts",
    "zombie.scripting.objects.Item.InstanceItem",
    "zombie.scripting.objects.Item.DoParam_VehiclePartModel",
    "zombie.scripting.objects.ModelKey.<init>",
    "zombie.scripting.entity.components.contextmenuconfig.ContextMenuConfigScript.load",
    "zombie.scripting.entity.components.contextmenuconfig.ContextMenuConfigScript.LoadEntry",
    "zombie.entity.components.combat.DurabilityScript.load",
    "zombie.iso.enums.MaterialType.<clinit>",
    "zombie.scripting.objects.ItemType.<clinit>",
    "zombie.scripting.objects.ModelScript.ScriptsLoaded",
    "zombie.characterTextures.BloodClothingType.fromString",
    "zombie.util.StringUtils.discardNullOrWhitespace",
    "zombie.scripting.entity.GameEntityScript.LoadComponentBlock",
    "zombie.scripting.entity.GameEntityScript.LoadAttribute",
    "zombie.entity.components.attributes.Attribute.<clinit>",
    "zombie.entity.components.attributes.Attribute.TypeFromName",
    "zombie.entity.components.attributes.Attribute.registerType",
    "zombie.scripting.objects.ResourceLocation.of",
    "zombie.scripting.objects.ResourceLocation.<init>",
    "zombie.scripting.objects.Registry.get",
    "zombie.scripting.entity.components.attributes.AttributesScript.parseKeyValue",
    "zombie.entity.ComponentType.<clinit>",
    "zombie.scripting.entity.components.fluids.FluidContainerScript.load",
    "zombie.scripting.entity.components.fluids.FluidContainerScript.OnScriptsLoaded",
    "zombie.scripting.entity.components.fluids.FluidContainerScript.loadBlockFluids",
    "zombie.scripting.entity.components.fluids.FluidContainerScript.readFluid",
    "zombie.scripting.entity.components.fluids.FluidContainerScript.getOrCreateFluidScript",
    "zombie.entity.components.fluids.FluidUtil.getMinContainerCapacity",
];

pub(super) const EVOLVED_RECIPE_WATCHES: &[&str] = &["zombie.scripting.objects.EvolvedRecipe.Load", lifecycle::RECIPE];

#[cfg(test)]
mod tests;
