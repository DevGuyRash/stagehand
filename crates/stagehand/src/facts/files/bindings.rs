//! AnimNode.Parse unmarshals fields by their JAXB names. AdvancedAnimator.LoadDefaults instead
//! takes the first MotionScale and RotationScale descendants and calls Float.parseFloat.
use super::{Element, select_node};
use crate::facts::{game_float, lua_number, typed};
use crate::game_api::{ClassFile, Loader, Member, Reader, skip_value};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

const NODE: &str = "zombie/core/skinnedmodel/advancedanimation/AnimNode";
const EVENT: &str = "zombie/core/skinnedmodel/advancedanimation/AnimEvent";
const CONDITION: &str = "zombie/core/skinnedmodel/advancedanimation/AnimCondition";
const BLEND: &str = "zombie/core/skinnedmodel/advancedanimation/Anim2DBlend";
const TRIANGLE: &str = "zombie/core/skinnedmodel/advancedanimation/Anim2DBlendTriangle";
const XML_ID: &str = "Ljavax/xml/bind/annotation/XmlID;";
const XML_IDREF: &str = "Ljavax/xml/bind/annotation/XmlIDREF;";
const XML_ELEMENT: &str = "Ljavax/xml/bind/annotation/XmlElement;";
const XML_ROOT: &str = "Ljavax/xml/bind/annotation/XmlRootElement;";

fn normalized(file: &str) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for part in Path::new(file).components() {
        match part {
            Component::Normal(s) => relative.push(s.to_str()?.to_ascii_lowercase()),
            Component::CurDir => {}
            Component::ParentDir if relative.pop() => {}
            _ => return None,
        }
    }
    Some(relative)
}

pub(in crate::facts) fn animator_defaults_file(file: &str) -> bool {
    normalized(file).as_deref() == Some(Path::new("animsets/defaults.xml"))
}

pub(in crate::facts) fn animset_node_file(file: &str) -> bool {
    normalized(file).is_some_and(|p| {
        p.starts_with("animsets")
            && p != Path::new("animsets/defaults.xml")
            && p.extension().is_some_and(|e| e == "xml")
    })
}

fn decimal(text: &str) -> Result<&str> {
    let value = text.trim_matches([' ', '\t', '\r', '\n']);
    ensure!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit() || b".+-Ee".contains(&b)),
        "unsupported XML numeric spelling {text:?}"
    );
    Ok(value)
}

fn float(text: &str) -> Result<f32> {
    let n: f32 = decimal(text)?.parse()?;
    ensure!(n.is_finite(), "nonfinite XML float {text:?}");
    Ok(n)
}

fn descendant<'a>(node: &'a Element, tag: &str) -> Option<&'a Element> {
    node.elements().find_map(|c| if c.tag == tag { Some(c) } else { descendant(c, tag) })
}

pub(super) fn defaults(root: &Element, path: &str, kind: Option<&str>) -> Result<String> {
    let selected = select_node(root, path, |_, _, _| Ok(()))?;
    let mut result = None;
    for tag in ["MotionScale", "RotationScale"] {
        let element = descendant(root, tag).with_context(|| format!("AdvancedAnimator.LoadDefaults requires {tag}"))?;
        let n = float(&element.value()?)?;
        if std::ptr::eq(element, selected) {
            result = Some(game_float(n));
        }
    }
    number(result.context("AdvancedAnimator.LoadDefaults does not bind this element")?, kind)
}

fn number(value: f64, kind: Option<&str>) -> Result<String> {
    if kind.is_none_or(|ty| ty == "number") { Ok(lua_number(value)) } else { typed(&value.to_string(), kind) }
}

// These JAXB annotations use string attributes. Refuse alternate adapters, namespaces, wrappers,
// explicit Java types and other directives on a field until their conversions can be verified.
fn annotation(class: &ClassFile, bytes: &[u8], wanted: &str) -> Result<Option<BTreeMap<String, String>>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let mut r = Reader { bytes, at: 0 };
    let mut result = None;
    let mut extra = Vec::new();
    for _ in 0..r.u16()? {
        let tag = class.utf8(r.u16()?).context("invalid annotation type")?;
        let mut pairs = BTreeMap::new();
        for _ in 0..r.u16()? {
            let key = class.utf8(r.u16()?).context("invalid annotation attribute")?;
            if tag == wanted && r.bytes.get(r.at) == Some(&b's') {
                r.u8()?;
                let value = class.utf8(r.u16()?).context("invalid annotation value")?;
                pairs.insert(key.to_string(), value.to_string());
            } else {
                skip_value(&mut r)?;
                if tag == wanted {
                    pairs.insert(key.to_string(), "<unsupported>".into());
                }
            }
        }
        if tag == wanted {
            result = Some(pairs);
        } else if tag.starts_with("Ljavax/xml/bind/") && tag != "Ljavax/xml/bind/annotation/XmlType;" {
            extra.push(tag);
        }
    }
    if let Some(ref mut m) = result {
        m.extend(extra.into_iter().map(|tag| (tag.to_owned(), String::new())));
    }
    Ok(result)
}

fn attribute<'a>(member: &'a Member, name: &str) -> Option<&'a [u8]> {
    member.attributes.iter().find(|(n, _)| n == name).map(|(_, b)| b.as_slice())
}

#[derive(Serialize)]
struct Field {
    name: String,
    descriptor: String,
    element_type: String,
    directives: BTreeMap<String, String>,
}

#[derive(Serialize)]
pub(super) struct Bindings {
    root: BTreeMap<String, String>,
    classes: BTreeMap<String, BTreeMap<String, Field>>,
    enums: BTreeMap<String, BTreeMap<String, String>>,
    blend_id: Option<String>,
}

impl Bindings {
    pub(super) fn fingerprint(&self) -> Result<String> {
        Ok(crate::facts::short_hash(&Sha256::digest(serde_json::to_vec(self)?)))
    }

    pub(super) fn read(loader: &mut Loader) -> Result<Option<Self>> {
        let Some(root_class) = loader.read(NODE)? else { return Ok(None) };
        let root = annotation(&root_class, &root_class.visible_annotations, XML_ROOT)?.unwrap_or_default();
        let mut schema = Self { root, classes: BTreeMap::new(), enums: BTreeMap::new(), blend_id: None };
        let mut queue = vec![NODE.to_owned()];
        let mut seen = BTreeSet::new();
        while let Some(name) = queue.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            let Some(class) = loader.read(&name)? else { continue };
            if class.access & 0x4000 != 0 {
                // An enum is Java userdata. If it inherits Enum.toString, an explicit string
                // projection is its constant name, which can differ from JAXB's XmlEnumValue.
                let xml_enum = annotation(&class, &class.visible_annotations, "Ljavax/xml/bind/annotation/XmlEnum;")?;
                if class.access & 0x0010 != 0
                    && class.super_class.as_deref() == Some("java/lang/Enum")
                    && !class.methods.iter().any(|m| m.name == "toString")
                    && xml_enum.is_none_or(|args| args.is_empty())
                {
                    let mut values = BTreeMap::new();
                    for field in class.fields.iter().filter(|f| f.access & 0x4000 != 0) {
                        let mut attrs = annotation(
                            &class,
                            attribute(field, "RuntimeVisibleAnnotations").unwrap_or_default(),
                            "Ljavax/xml/bind/annotation/XmlEnumValue;",
                        )?
                        .unwrap_or_default();
                        let xml = attrs.remove("value").unwrap_or_else(|| field.name.clone());
                        ensure!(
                            attrs.is_empty() && values.insert(xml, field.name.clone()).is_none(),
                            "ambiguous or unsupported JAXB enum {name}"
                        );
                    }
                    schema.enums.insert(name, values);
                }
                continue;
            }
            if !matches!(name.as_str(), NODE | EVENT | CONDITION | BLEND | TRIANGLE) {
                continue;
            }
            let mut fields = BTreeMap::new();
            for field in &class.fields {
                if field.access & 0x0008 != 0 {
                    continue;
                }
                let Some(bytes) = attribute(field, "RuntimeVisibleAnnotations") else { continue };
                if name == BLEND
                    && field.name == "referenceId"
                    && field.descriptor == "Ljava/lang/String;"
                    && let Some(mut attrs) = annotation(&class, bytes, "Ljavax/xml/bind/annotation/XmlAttribute;")?
                    && attrs.remove(XML_ID).is_some()
                    && attrs.len() == 1
                {
                    schema.blend_id = attrs.remove("name");
                }
                let Some(mut directives) = annotation(&class, bytes, XML_ELEMENT)? else { continue };
                let tag = directives.remove("name").filter(|n| n != "##default").unwrap_or_else(|| field.name.clone());
                let ty = match field.descriptor.as_str() {
                    "Ljava/util/List;" => attribute(field, "Signature")
                        .and_then(|s| <[u8; 2]>::try_from(s).ok())
                        .and_then(|b| class.utf8(u16::from_be_bytes(b)))
                        .and_then(|s| s.strip_prefix("Ljava/util/List<")?.strip_suffix(">;"))
                        .unwrap_or(""),
                    desc => desc.strip_prefix('[').unwrap_or(desc),
                };
                if let Some(child) = object(ty).filter(|n| n.starts_with("zombie/")) {
                    queue.push(child.to_owned());
                }
                let entry = Field {
                    name: field.name.clone(),
                    descriptor: field.descriptor.clone(),
                    element_type: ty.to_owned(),
                    directives,
                };
                ensure!(fields.insert(tag.clone(), entry).is_none(), "ambiguous JAXB element {name}.{tag}");
            }
            schema.classes.insert(name, fields);
        }
        Ok(Some(schema))
    }

    fn field(&self, owner: &str, name: &str) -> Result<&Field> {
        let f = self
            .classes
            .get(owner)
            .and_then(|c| c.get(name))
            .with_context(|| format!("no verified JAXB field for <{name}> on {owner}"))?;
        ensure!(f.directives.is_empty(), "unsupported JAXB directives on {owner}.{}", f.name);
        Ok(f)
    }

    fn member(&self, owner: &str, name: &str) -> Option<(&str, &Field)> {
        self.classes.get(owner)?.iter().find(|(_, f)| f.name == name).map(|(tag, f)| (tag.as_str(), f))
    }

    fn child_text(&self, node: &Element, owner: &str, field: &str) -> Result<Option<String>> {
        let (tag, binding) =
            self.member(owner, field).with_context(|| format!("missing JAXB field {owner}.{field}"))?;
        ensure!(binding.directives.is_empty(), "unsupported JAXB directives on {owner}.{field}");
        node.elements().filter(|e| e.tag == tag).last().map(Element::value).transpose()
    }

    fn validate_conditions(&self, root: &Element, tag: &str) -> Result<()> {
        for condition in root.elements().filter(|e| e.tag == tag) {
            let value = self.child_text(condition, CONDITION, "value")?.unwrap_or_default();
            let kind = self.child_text(condition, CONDITION, "type")?;
            let enum_name = self
                .member(CONDITION, "type")
                .and_then(|(_, f)| object(&f.element_type))
                .and_then(|t| self.enums.get(t))
                .context("unrecognized AnimCondition type binding")?;
            let kind = match kind {
                None => Some("STRING"),
                Some(ref k) => enum_name.get(k).map(String::as_str),
            };
            ensure!(
                value.is_empty() || kind.is_some(),
                "AnimCondition.parseValue needs a valid condition type for {value:?}"
            );
            if matches!(kind, Some("STRING" | "STRNEQ")) {
                let value = if value.is_empty() {
                    self.child_text(condition, CONDITION, "stringValue")?.unwrap_or_default()
                } else {
                    value
                };
                if value.contains("$this") || value.contains("$source") {
                    let replacement = self.child_text(root, NODE, "name")?.unwrap_or_default();
                    ensure!(
                        !replacement.contains(['$', '\\']),
                        "cannot verify AnimCondition.parse regex substitution using node name {replacement:?}"
                    );
                }
            }
        }
        Ok(())
    }

    fn validate_triangles(&self, root: &Element, tag: &str) -> Result<()> {
        let mut triangles = root.elements().filter(|e| e.tag == tag).peekable();
        if triangles.peek().is_none() {
            return Ok(());
        }
        let (blends, _) = self.member(NODE, "blends2d").context("missing AnimNode blend list binding")?;
        let id_tag = self.blend_id.as_deref().context("unrecognized blend JAXB ID attribute")?;
        let mut ids = BTreeSet::new();
        for blend in root.elements().filter(|e| e.tag == blends) {
            let id = blend.attribute(id_tag);
            if !id.is_empty() {
                ensure!(ids.insert(id) && !id.contains(char::is_whitespace), "ambiguous JAXB blend ID {id:?}");
            }
        }
        for tri in triangles {
            for field in ["node1", "node2", "node3"] {
                let (tag, binding) = self.member(TRIANGLE, field).context("missing triangle field binding")?;
                ensure!(
                    binding.directives.len() == 1
                        && binding.directives.contains_key(XML_IDREF)
                        && object(&binding.element_type) == Some(BLEND),
                    "unrecognized triangle IDREF for {field}"
                );
                let id = tri
                    .elements()
                    .filter(|e| e.tag == tag)
                    .last()
                    .with_context(|| format!("missing triangle reference {field}"))?
                    .value()?;
                ensure!(ids.contains(id.as_str()), "triangle {field} refers to unknown blend ID {id:?}");
            }
        }
        Ok(())
    }

    fn event_tag(&self, field_name: &str, desc: &str) -> Result<&str> {
        self.classes
            .get(EVENT)
            .and_then(|fields| {
                fields.iter().find_map(|(tag, f)| {
                    (f.name == field_name && f.descriptor == desc && f.directives.is_empty()).then_some(tag.as_str())
                })
            })
            .with_context(|| format!("unrecognized AnimEvent.{field_name} binding"))
    }

    pub(super) fn validate(&self, root: &Element) -> Result<()> {
        ensure!(
            self.root.len() == 1 && self.root.get("name") == Some(&root.tag),
            "no verified JAXB AnimNode root binding for <{}>",
            root.tag
        );
        if let Some((tag, _)) = self.member(NODE, "conditions") {
            self.validate_conditions(root, tag)?;
        }
        if let Some((tag, _)) = self.member(NODE, "blendTris") {
            self.validate_triangles(root, tag)?;
        }
        let fields = self.classes.get(NODE).context("game has no AnimNode fields")?;
        let Some((events, binding)) = fields.iter().find(|(_, f)| f.name == "events") else { return Ok(()) };
        for event in root.elements().filter(|e| &e.tag == events) {
            ensure!(
                binding.descriptor == "Ljava/util/List;" && object(&binding.element_type) == Some(EVENT),
                "unrecognized AnimNode.events collection"
            );
            let name_tag = self.event_tag("eventName", "Ljava/lang/String;")?;
            let event_name = event
                .elements()
                .filter(|e| e.tag == name_tag)
                .last()
                .map(Element::value)
                .transpose()?
                .unwrap_or_default();
            if event_name.eq_ignore_ascii_case("SetVariable") || event_name.eq_ignore_ascii_case("FlagWhileAlive") {
                let param_tag = self.event_tag("parameterValue", "Ljava/lang/String;")?;
                ensure!(
                    event.elements().any(|e| e.tag == param_tag),
                    "AnimNode.Parse needs the parameter of {event_name} to construct its event"
                );
            }
        }
        Ok(())
    }

    pub(super) fn literal(&self, root: &Element, path: &str, kind: Option<&str>) -> Result<String> {
        let selected = select_node(root, path, |parent, tag, nodes| {
            if std::ptr::eq(parent, root) && self.field(NODE, tag)?.name == "events" && nodes.len() > 1 {
                let time_tag = self.event_tag("timePc", "F")?;
                let mut times = Vec::with_capacity(nodes.len());
                for e in nodes.iter() {
                    let mut matching = e.elements().filter(|n| n.tag == time_tag);
                    let time = matching.next().map(|e| float(&e.value()?)).transpose()?.unwrap_or(0.);
                    ensure!(matching.next().is_none(), "duplicate event time in indexed selection");
                    times.push((time, *e));
                }
                times.sort_by(|a, b| a.0.total_cmp(&b.0));
                nodes.clear();
                nodes.extend(times.into_iter().map(|(_, e)| e));
            }
            Ok(())
        })?;
        let mut owner = NODE;
        let mut steps = path.split('/').peekable();
        while let Some(segment) = steps.next() {
            let name = segment.split('[').next().unwrap_or_default();
            let f = self.field(owner, name)?;
            ensure!(
                owner != NODE || f.name != "speedScaleVariable",
                "AnimNode.Parse can replace speedScaleVariable after JAXB"
            );
            if steps.peek().is_none() {
                return self.scalar(&f.element_type, &selected.value()?, kind);
            }
            // Conditions, blend structures and other nested objects have their own post-load code.
            ensure!(
                owner == NODE && f.name == "events" && object(&f.element_type) == Some(EVENT),
                "unverified post-load XML binding through {owner}.{}",
                f.name
            );
            if let Some((_, predicate)) = segment.split_once('[')
                && let Some((key, _)) = predicate.split_once('=')
            {
                ensure!(
                    self.field(EVENT, key)?.element_type == "Ljava/lang/String;",
                    "XML event predicates require a bound string field"
                );
            }
            owner = EVENT;
        }
        bail!("empty XML binding path")
    }

    fn scalar(&self, desc: &str, raw: &str, kind: Option<&str>) -> Result<String> {
        let text = raw.trim_matches([' ', '\t', '\r', '\n']);
        let (value, ty) = match desc {
            "Ljava/lang/String;" => (raw.to_string(), "string"),
            "F" => return number(game_float(float(raw)?), kind),
            "D" => {
                let n: f64 = decimal(raw)?.parse()?;
                ensure!(n.is_finite(), "nonfinite XML double {raw:?}");
                return number(n, kind);
            }
            "I" => (text.parse::<i32>()?.to_string(), "number"),
            "B" => (text.parse::<i8>()?.to_string(), "number"),
            "S" => (text.parse::<i16>()?.to_string(), "number"),
            "J" => (text.parse::<i64>()?.to_string(), "number"),
            "Z" => match text {
                "true" | "1" => ("true".into(), "boolean"),
                "false" | "0" => ("false".into(), "boolean"),
                _ => bail!("unsupported JAXB boolean spelling {raw:?}"),
            },
            _ if kind == Some("string") => {
                let constant = object(desc)
                    .and_then(|class| self.enums.get(class))
                    .and_then(|values| values.get(raw))
                    .with_context(|| format!("JAXB type {desc} has no verified string projection for {raw:?}"))?;
                (constant.clone(), "string")
            }
            _ => bail!("JAXB type {desc} does not supply a verified Lua scalar for {raw:?}"),
        };
        typed(&value, kind.or(Some(ty)))
    }
}

fn object(desc: &str) -> Option<&str> {
    desc.strip_prefix('L')?.strip_suffix(';')
}
