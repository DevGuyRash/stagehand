//! The game's Lua API, read from its jar's class files (no JVM): every class the game exposes to Lua with what Kahlua
//! gives it, and every global function.
//!
//! What Kahlua exposes is read from the game's own code rather than written down here:
//! - the classes are those `LuaManager$Exposer.exposeAll` hands to `setExposed`, itself or through the static
//!   `setExposed(exposer)` helpers it calls, less those Kahlua's exposer refuses outright (a static set of classes in
//!   `LuaJavaClassExposer`); a class it loads only to expose single methods (`getMethod` then `exposeMethod`) has just
//!   those. The game's exposer overrides `shouldExpose` with membership of that set, so a class Kahlua reaches from an
//!   exposed one is not exposed for having an exposed class above it, and `instanceof` knows only those classes;
//! - a class's instance methods are Java's `getMethods` (its own public methods, its superclasses' and its
//!   interfaces'), less the static ones, those marked with the annotation the exposer checks (`isAnnotationPresent`,
//!   `zombie.HiddenFromLua` today) and `Object`'s methods the exposer names in another static set;
//! - its table holds its public static methods (its superclasses' too), its public static fields (its supertypes'
//!   too) and `new` when it has a public constructor and is neither abstract nor an interface;
//! - the global functions are `@LuaMethod(global = true)` on `LuaManager$GlobalObject`, and the names the game's Java
//!   puts into the environment with `rawset`.
//!
//! A supertype the jar does not hold (the JDK's) is read from the Java runtime the game ships (`jre64/lib/modules`, a
//! jimage). A class with a supertype found in neither is marked unchecked: its methods are known to be at least those
//! listed, not at most.

use crate::display_path;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;

/// A class file's constant pool, as far as the reading here needs it.
#[derive(Debug, Clone)]
pub(crate) enum Constant {
    Utf8(JavaText),
    Class(u16),
    Integer(i32),
    /// A float, by its bits.
    Float(u32),
    Long(i64),
    /// A double, by its bits.
    Double(u64),
    String(u16),
    /// A method or interface-method reference: its class and its name-and-type.
    Method(u16, u16),
    /// A field reference: its class and its name-and-type.
    Field(u16, u16),
    /// A name and its descriptor.
    NameAndType(u16, u16),
    /// A method type, by its descriptor.
    MethodType(u16),
    /// A method handle: its kind and the reference it names.
    MethodHandle(u8, u16),
    /// A dynamic constant (one value, however many instructions load it): its bootstrap method's index and its
    /// name-and-type.
    Dynamic(u16, u16),
    /// A call site an `invokedynamic` links (each instruction its own): its bootstrap method's index and its
    /// name-and-type.
    InvokeDynamic(u16, u16),
    Other,
    /// The unusable slot after a long or a double.
    Gap,
}

pub(crate) struct ClassFile {
    pub pool: Vec<Constant>,
    pub access: u16,
    /// Its own name, as the class file writes it (`zombie/inventory/InventoryItem`).
    pub name: String,
    /// The superclass's name (none for `java.lang.Object`), as the class file writes it.
    pub super_class: Option<String>,
    pub interfaces: Vec<String>,
    pub visible_annotations: Vec<u8>,
    pub fields: Vec<Member>,
    pub methods: Vec<Member>,
    /// Its `BootstrapMethods`: each entry's method handle and static arguments, by their constants.
    pub bootstrap: Vec<(u16, Vec<u16>)>,
}

pub(crate) struct Member {
    pub access: u16,
    pub name: String,
    /// Its type (`(Lzombie/inventory/InventoryItem;I)V`).
    pub descriptor: String,
    pub attributes: Vec<(String, Vec<u8>)>,
}

const ACC_PUBLIC: u16 = 0x0001;
const ACC_STATIC: u16 = 0x0008;
const ACC_INTERFACE: u16 = 0x0200;

pub(crate) struct Reader<'a> {
    pub bytes: &'a [u8],
    pub at: usize,
}

impl<'a> Reader<'a> {
    pub fn u8(&mut self) -> Result<u8> {
        let v = *self.bytes.get(self.at).context("class file ends early")?;
        self.at += 1;
        Ok(v)
    }
    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from(self.u8()?) << 8 | u16::from(self.u8()?))
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from(self.u16()?) << 16 | u32::from(self.u16()?))
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|e| *e <= self.bytes.len()).context("class file ends early")?;
        let s = &self.bytes[self.at..end];
        self.at = end;
        Ok(s)
    }
}

/// A Java String may contain an unpaired UTF-16 surrogate. Keep the common Unicode case
/// directly usable as Rust text and encode every original code unit in hex in the other case. The dot prefix
/// cannot occur in a JVM internal class name, unqualified member name or descriptor.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum JavaText {
    Unicode(Box<str>),
    Unpaired(Box<str>),
}

impl JavaText {
    fn symbol(&self) -> &str {
        match self {
            Self::Unicode(s) | Self::Unpaired(s) => s,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Unicode(s) => Some(s),
            Self::Unpaired(_) => None,
        }
    }
}

/// Java's modified UTF-8, as class files write names: each UTF-16 unit in one to three bytes (a character beyond the
/// basic plane as its two surrogates, NUL as two bytes).
fn modified_utf8(bytes: &[u8]) -> Result<JavaText> {
    if bytes.is_ascii() && !bytes.contains(&0) {
        return Ok(JavaText::Unicode(std::str::from_utf8(bytes)?.into()));
    }
    let mut units = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        let (unit, width) = match rest {
            [a @ 1..=0x7F, ..] => (u16::from(*a), 1),
            [0xC0, 0x80, ..] => (0, 2),
            [a @ 0xC2..=0xDF, b @ 0x80..=0xBF, ..] => (u16::from(a & 31) << 6 | u16::from(b & 63), 2),
            [a @ 0xE0..=0xEF, b @ 0x80..=0xBF, c @ 0x80..=0xBF, ..] if *a != 0xE0 || *b >= 0xA0 => {
                (u16::from(a & 15) << 12 | u16::from(b & 63) << 6 | u16::from(c & 63), 3)
            }
            _ => bail!("invalid Java modified UTF-8 at byte {}", bytes.len() - rest.len()),
        };
        units.push(unit);
        rest = &rest[width..];
    }
    Ok(match String::from_utf16(&units) {
        Ok(s) => JavaText::Unicode(s.into_boxed_str()),
        Err(_) => {
            use std::fmt::Write;
            let mut name = String::from(".utf16:");
            for unit in units {
                write!(name, "{unit:04x}")?;
            }
            JavaText::Unpaired(name.into_boxed_str())
        }
    })
}

pub(crate) fn parse_class(bytes: &[u8]) -> Result<ClassFile> {
    let mut r = Reader { bytes, at: 0 };
    if r.u32()? != 0xCAFE_BABE {
        bail!("not a class file");
    }
    r.take(4)?;
    let count = r.u16()? as usize;
    let mut pool = Vec::with_capacity(count);
    pool.push(Constant::Other);
    while pool.len() < count {
        let tag = r.u8()?;
        let c = match tag {
            1 => {
                let n = r.u16()? as usize;
                Constant::Utf8(modified_utf8(r.take(n)?)?)
            }
            3 => Constant::Integer(r.u32()? as i32),
            4 => Constant::Float(r.u32()?),
            5 | 6 => {
                if pool.len() + 1 >= count {
                    bail!("a long or a double in the constant pool's last slot");
                }
                let bits = u64::from(r.u32()?) << 32 | u64::from(r.u32()?);
                let wide = if tag == 5 { Constant::Long(bits as i64) } else { Constant::Double(bits) };
                pool.push(wide);
                Constant::Gap
            }
            7 => Constant::Class(r.u16()?),
            8 => Constant::String(r.u16()?),
            16 => Constant::MethodType(r.u16()?),
            19 | 20 => {
                r.take(2)?;
                Constant::Other
            }
            10 | 11 => Constant::Method(r.u16()?, r.u16()?),
            12 => Constant::NameAndType(r.u16()?, r.u16()?),
            9 => Constant::Field(r.u16()?, r.u16()?),
            17 => Constant::Dynamic(r.u16()?, r.u16()?),
            18 => Constant::InvokeDynamic(r.u16()?, r.u16()?),
            15 => Constant::MethodHandle(r.u8()?, r.u16()?),
            t => bail!("unknown constant tag {t}"),
        };
        pool.push(c);
    }
    let utf8 = |i: u16| match pool.get(i as usize) {
        Some(Constant::Utf8(s)) => s.symbol().to_owned(),
        _ => String::new(),
    };
    let class_name = |i: u16| match pool.get(i as usize) {
        Some(Constant::Class(n)) => Some(utf8(*n)),
        _ => None,
    };
    let access = r.u16()?;
    let name = class_name(r.u16()?).unwrap_or_default();
    let super_class = class_name(r.u16()?);
    let mut interfaces = Vec::new();
    for _ in 0..r.u16()? {
        if let Some(name) = class_name(r.u16()?) {
            interfaces.push(name);
        }
    }
    let members = |r: &mut Reader| -> Result<Vec<Member>> {
        let n = r.u16()? as usize;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let access = r.u16()?;
            let name = utf8(r.u16()?);
            let descriptor = utf8(r.u16()?);
            let attrs = r.u16()? as usize;
            let mut attributes = Vec::with_capacity(attrs);
            for _ in 0..attrs {
                let an = utf8(r.u16()?);
                let len = r.u32()? as usize;
                attributes.push((an, r.take(len)?.to_vec()));
            }
            out.push(Member { access, name, descriptor, attributes });
        }
        Ok(out)
    };
    let fields = members(&mut r)?;
    let methods = members(&mut r)?;
    let mut bootstrap = Vec::new();
    let mut visible_annotations = Vec::new();
    for _ in 0..r.u16()? {
        let attribute = utf8(r.u16()?);
        let len = r.u32()? as usize;
        let mut a = Reader { bytes: r.take(len)?, at: 0 };
        if attribute == "RuntimeVisibleAnnotations" {
            visible_annotations = a.bytes.to_vec();
        } else if attribute == "BootstrapMethods" {
            for _ in 0..a.u16()? {
                let handle = a.u16()?;
                let args = (0..a.u16()?).map(|_| a.u16()).collect::<Result<Vec<u16>>>()?;
                bootstrap.push((handle, args));
            }
        }
    }
    Ok(ClassFile { pool, access, name, super_class, interfaces, visible_annotations, fields, methods, bootstrap })
}

impl ClassFile {
    /// A pool entry used as an identifier, including an encoded non-Unicode identifier.
    pub fn utf8(&self, i: u16) -> Option<&str> {
        Some(self.text(i)?.symbol())
    }

    pub fn text(&self, i: u16) -> Option<&JavaText> {
        match self.pool.get(i as usize) {
            Some(Constant::Utf8(s)) => Some(s),
            _ => None,
        }
    }

    pub fn class_name(&self, i: u16) -> Option<&str> {
        match self.pool.get(i as usize) {
            Some(Constant::Class(n)) => self.utf8(*n),
            _ => None,
        }
    }

    pub(crate) fn string(&self, i: u16) -> Option<&str> {
        match self.pool.get(i as usize) {
            Some(Constant::String(u)) => self.text(*u)?.as_str(),
            _ => None,
        }
    }

    /// The name of the method a call's constant names.
    pub(crate) fn method_name(&self, i: u16) -> Option<&str> {
        match self.pool.get(i as usize) {
            Some(Constant::Method(_, nat)) => match self.pool.get(*nat as usize) {
                Some(Constant::NameAndType(name, _)) => self.utf8(*name),
                _ => None,
            },
            _ => None,
        }
    }

    fn method(&self, name: &str) -> Option<&Member> {
        self.methods.iter().find(|m| m.name == name)
    }

    /// The class and name of the field a constant refers to.
    pub(crate) fn field(&self, i: u16) -> Option<(&str, &str)> {
        match self.pool.get(i as usize) {
            Some(Constant::Field(owner, nat)) => match self.pool.get(*nat as usize) {
                Some(Constant::NameAndType(name, _)) => Some((self.class_name(*owner)?, self.utf8(*name)?)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The class a call's constant is a method of.
    pub(crate) fn method_owner(&self, i: u16) -> Option<&str> {
        match self.pool.get(i as usize) {
            Some(Constant::Method(owner, _)) => self.class_name(*owner),
            _ => None,
        }
    }
}

/// A member's code: its `Code` attribute's instructions.
pub(crate) fn code(member: &Member) -> Option<&[u8]> {
    let (_, attr) = member.attributes.iter().find(|(n, _)| n == "Code")?;
    let len = u32::from_be_bytes(attr.get(4..8)?.try_into().ok()?) as usize;
    attr.get(8..8usize.checked_add(len)?)
}

/// What the reading here needs of an instruction: a constant it loads, a method it calls, a static field it reads, or
/// where an `ifeq` jumps to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Step {
    Load(u16),
    Call(u16),
    GetStatic(u16),
    IfZero(usize),
    Other,
}

/// A method's code as instructions: where each starts and its opcode, by the JVM's own lengths (switches and `wide`
/// included). Code that ends inside an instruction, or that the JVM's verifier would refuse for its shape (a `wide` of
/// an instruction that has no wide form, a `tableswitch` whose range is empty), is refused.
pub(crate) fn instructions(code: &[u8]) -> Result<Vec<(usize, u8)>> {
    let mut out = Vec::new();
    let mut pc = 0usize;
    let byte = |at: usize| code.get(at).copied().context("code ends inside an instruction");
    let int =
        |at: usize| -> Result<i32> { Ok(i32::from_be_bytes([byte(at)?, byte(at + 1)?, byte(at + 2)?, byte(at + 3)?])) };
    while pc < code.len() {
        let op = code[pc];
        let length = match op {
            0x10 | 0x12 | 0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => 2,
            0x11 | 0x13 | 0x14 | 0x84 | 0x99..=0xa8 | 0xb2..=0xb8 | 0xbb | 0xbd | 0xc0 | 0xc1 | 0xc6 | 0xc7 => 3,
            0xc5 => 4,
            0xb9 | 0xba | 0xc8 | 0xc9 => 5,
            0xc4 => match byte(pc + 1)? {
                0x84 => 6,
                0x15..=0x19 | 0x36..=0x3a | 0xa9 => 4,
                inner => bail!("a wide {inner:#04x}, which has no wide form"),
            },
            0xaa => {
                let base = (pc + 4) & !3;
                let (low, high) = (int(base + 4)?, int(base + 8)?);
                if high < low {
                    bail!("a tableswitch from {low} to {high}");
                }
                let entries = usize::try_from(i64::from(high) - i64::from(low) + 1).context("a bad tableswitch")?;
                (base + 12)
                    .checked_add(entries.checked_mul(4).context("a bad tableswitch")?)
                    .context("a bad tableswitch")?
                    - pc
            }
            0xab => {
                let base = (pc + 4) & !3;
                let pairs = usize::try_from(int(base + 4)?).context("a bad lookupswitch")?;
                (base + 8)
                    .checked_add(pairs.checked_mul(8).context("a bad lookupswitch")?)
                    .context("a bad lookupswitch")?
                    - pc
            }
            _ => 1,
        };
        if pc.checked_add(length).is_none_or(|end| end > code.len()) {
            bail!("code ends inside an instruction");
        }
        out.push((pc, op));
        pc += length;
    }
    Ok(out)
}

/// A method's code as instructions, each with where it starts and what the reading here needs of it.
pub(crate) fn steps(code: &[u8]) -> Result<Vec<(usize, Step)>> {
    let word = |at: usize| u16::from(code[at]) << 8 | u16::from(code[at + 1]);
    let mut out = Vec::new();
    for (pc, op) in instructions(code)? {
        let step = match op {
            0x12 => Step::Load(u16::from(code[pc + 1])),
            0x13 | 0x14 => Step::Load(word(pc + 1)),
            0xb2 => Step::GetStatic(word(pc + 1)),
            0x99 => {
                let offset = i16::from_be_bytes([code[pc + 1], code[pc + 2]]);
                Step::IfZero(pc.checked_add_signed(isize::from(offset)).context("a branch before the code")?)
            }
            0xb6..=0xb9 => Step::Call(word(pc + 1)),
            _ => Step::Other,
        };
        out.push((pc, step));
    }
    Ok(out)
}

/// For each call of a method named `name` in `method`'s code, the constants loaded since the call before it, in
/// order: the arguments a call is handed when they are constants.
fn calls_with_constants(class: &ClassFile, method: &Member, name: &str) -> Result<Vec<Vec<u16>>> {
    let Some(code) = code(method) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    let mut loaded = Vec::new();
    for (_, step) in steps(code)? {
        match step {
            Step::Load(i) => loaded.push(i),
            Step::Call(i) => {
                if class.method_name(i) == Some(name) {
                    out.push(std::mem::take(&mut loaded));
                }
                loaded.clear();
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The classes and single methods `exposeAll` exposes.
type Exposed = (BTreeSet<String>, BTreeMap<String, BTreeSet<String>>);

/// What `exposeAll` does: the classes it hands to `setExposed`, those the static `setExposed(exposer)` helpers it calls
/// on other classes hand over in turn, and the single methods it exposes on classes it does not (`getMethod(<name>)`
/// on a class constant, then `exposeMethod`).
fn exposed_by(exposer: &ClassFile, loader: &mut Loader) -> Result<Exposed> {
    let method = exposer.method("exposeAll").context("LuaManager$Exposer has no exposeAll")?;
    let mut out: Exposed = (BTreeSet::new(), BTreeMap::new());
    let mut helpers_seen = BTreeSet::new();
    walk_exposer(exposer, method, loader, &mut out, &mut helpers_seen)?;
    Ok(out)
}

fn walk_exposer(
    class: &ClassFile,
    method: &Member,
    loader: &mut Loader,
    out: &mut Exposed,
    helpers_seen: &mut BTreeSet<String>,
) -> Result<()> {
    let Some(code) = code(method) else { return Ok(()) };
    let mut loaded: Vec<u16> = Vec::new();
    let mut pending: Option<(String, String)> = None;
    let steps = steps(code)?;
    let mut skip_to = 0;
    for (n, &(pc, step)) in steps.iter().enumerate() {
        if pc < skip_to {
            continue;
        }
        // `if (Core.debug) { ... }`: what only a debug build exposes is not what Lua sees in the game as played.
        if let Step::GetStatic(f) = step
            && class.field(f).is_some_and(|(owner, name)| owner.ends_with("/Core") && name == "debug")
            && let Some(&(_, Step::IfZero(target))) = steps.get(n + 1)
        {
            skip_to = target;
            continue;
        }
        match step {
            Step::Load(i) => loaded.push(i),
            Step::Call(i) => {
                match class.method_name(i) {
                    Some("setExposed") => {
                        let classes: Vec<String> =
                            loaded.iter().filter_map(|c| class.class_name(*c)).map(str::to_string).collect();
                        if !classes.is_empty() {
                            out.0.extend(classes);
                        } else if let Some(owner) = class.method_owner(i).map(str::to_string)
                            && helpers_seen.insert(owner.clone())
                            && let Some(helper) = loader.class(&owner)
                        {
                            // A helper handed the exposer: what its own setExposed hands over counts too.
                            let methods: Vec<&Member> = helper
                                .methods
                                .iter()
                                .filter(|m| m.name == "setExposed" && m.access & ACC_STATIC != 0)
                                .collect();
                            for m in methods {
                                walk_exposer(&helper, m, loader, out, helpers_seen)?;
                            }
                        }
                    }
                    Some("getMethod") => {
                        let owner = loaded.iter().find_map(|c| class.class_name(*c));
                        let name = loaded.iter().find_map(|c| class.string(*c));
                        pending = owner.zip(name).map(|(c, n)| (c.to_string(), n.to_string()));
                    }
                    Some("exposeMethod") => {
                        if let Some((owner, name)) = pending.take() {
                            out.1.entry(owner).or_default().insert(name);
                        }
                    }
                    _ => {}
                }
                loaded.clear();
            }
            _ => {}
        }
    }
    Ok(())
}

/// What Kahlua's exposer refuses, read from its own code: the annotations it checks with `isAnnotationPresent`, the
/// names of `Object`'s methods in the set of strings its static initializer builds, and the classes in its set of
/// classes.
#[derive(Debug, Default)]
struct Refused {
    annotations: BTreeSet<String>,
    object_methods: BTreeSet<String>,
    classes: BTreeSet<String>,
}

fn refused_by(lua_exposer: &ClassFile) -> Result<Refused> {
    let mut refused = Refused::default();
    for method in &lua_exposer.methods {
        for loaded in calls_with_constants(lua_exposer, method, "isAnnotationPresent")? {
            refused.annotations.extend(loaded.iter().filter_map(|c| lua_exposer.class_name(*c)).map(str::to_string));
        }
    }
    if let Some(init) = lua_exposer.method("<clinit>") {
        for loaded in calls_with_constants(lua_exposer, init, "of")? {
            let strings: Vec<&str> = loaded.iter().filter_map(|c| lua_exposer.string(*c)).collect();
            let classes: Vec<&str> = loaded.iter().filter_map(|c| lua_exposer.class_name(*c)).collect();
            if !strings.is_empty() && classes.is_empty() {
                refused.object_methods.extend(strings.into_iter().map(str::to_string));
            } else if !classes.is_empty() && strings.is_empty() {
                refused.classes.extend(classes.into_iter().map(str::to_string));
            }
        }
    }
    Ok(refused)
}

/// Whether a member carries one of these annotations (runtime-visible, as `isAnnotationPresent` sees them).
fn annotated(class: &ClassFile, member: &Member, annotations: &BTreeSet<String>) -> bool {
    member.attributes.iter().filter(|(n, _)| n == "RuntimeVisibleAnnotations").any(|(_, bytes)| {
        let mut r = Reader { bytes, at: 0 };
        let Ok(count) = r.u16() else { return false };
        for _ in 0..count {
            let Ok(kind) = r.u16() else { return false };
            let kind = class.utf8(kind).unwrap_or("");
            if kind.strip_prefix('L').and_then(|k| k.strip_suffix(';')).is_some_and(|k| annotations.contains(k)) {
                return true;
            }
            if skip_pairs(&mut r).is_err() {
                return false;
            }
        }
        false
    })
}

pub(crate) fn skip_value(r: &mut Reader) -> Result<()> {
    skip_value_within(r, 0)
}

/// An annotation's value skipped, nested at most 64 deep: no real annotation nests further, and a file that does is
/// refused rather than read to the end of the stack.
fn skip_value_within(r: &mut Reader, depth: usize) -> Result<()> {
    if depth > 64 {
        bail!("an annotation nests too deep");
    }
    match r.u8()? {
        b'e' => {
            r.take(4)?;
        }
        b'@' => {
            r.take(2)?;
            skip_pairs_within(r, depth + 1)?;
        }
        b'[' => {
            for _ in 0..r.u16()? {
                skip_value_within(r, depth + 1)?;
            }
        }
        _ => {
            r.take(2)?;
        }
    }
    Ok(())
}

fn skip_pairs(r: &mut Reader) -> Result<()> {
    skip_pairs_within(r, 0)
}

fn skip_pairs_within(r: &mut Reader, depth: usize) -> Result<()> {
    for _ in 0..r.u16()? {
        r.take(2)?;
        skip_value_within(r, depth)?;
    }
    Ok(())
}

/// The names a class's code stores straight into a Lua table with `rawset("<name>", value)`: how the game's Java puts
/// globals such as `Events` into the Lua environment. The name is the first string handed to the call.
pub(crate) fn rawset_names(class: &ClassFile) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for method in &class.methods {
        for loaded in calls_with_constants(class, method, "rawset")? {
            if let Some(name) = loaded.iter().find_map(|c| class.string(*c)) {
                out.push(name.to_string());
            }
        }
    }
    Ok(out)
}

/// The names of a class's `@LuaMethod(name = ..., global = true)` methods.
pub(crate) fn global_functions(class: &ClassFile) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for m in &class.methods {
        for (name, bytes) in &m.attributes {
            if name != "RuntimeVisibleAnnotations" {
                continue;
            }
            let mut r = Reader { bytes, at: 0 };
            for _ in 0..r.u16()? {
                let kind = class.utf8(r.u16()?).unwrap_or("").to_string();
                let (mut lua_name, mut global) = (None, false);
                for _ in 0..r.u16()? {
                    let element = class.utf8(r.u16()?).unwrap_or("").to_string();
                    let at = r.at;
                    let tag = r.u8()?;
                    if kind.ends_with("/LuaMethod;") && tag == b's' && element == "name" {
                        lua_name = class.text(r.u16()?).and_then(JavaText::as_str).map(str::to_string);
                    } else if kind.ends_with("/LuaMethod;") && tag == b'Z' && element == "global" {
                        global = matches!(class.pool.get(r.u16()? as usize), Some(Constant::Integer(1)));
                    } else {
                        r.at = at;
                        skip_value(&mut r)?;
                    }
                }
                if global {
                    out.push(lua_name.unwrap_or_else(|| m.name.clone()));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// `java.lang.Object`'s public methods, which every Java object has: the language's, used only when the game's own
/// runtime cannot be read to give them.
const OBJECT_METHODS: &[&str] = &["equals", "getClass", "hashCode", "notify", "notifyAll", "toString", "wait"];

/// The class files in a Java runtime's `lib/modules` (a jimage, format 1.0): its index read once, each class read
/// from it by its offset when asked for. A resource stored compressed is passed over.
struct Jimage {
    file: std::fs::File,
    length: u64,
    /// Where the resources start: just after the index.
    content: u64,
    /// Each class's offset from `content` and its size, by its name (`java/util/ArrayList`).
    classes: HashMap<String, (u64, usize)>,
}

impl Jimage {
    fn open(path: &Path) -> Result<Jimage> {
        use std::io::Seek;
        let mut file = std::fs::File::open(path).with_context(|| format!("open {}", display_path(path)))?;
        let length = file.metadata()?.len();
        let mut header = [0u8; 28];
        file.read_exact(&mut header)?;
        let word = |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]) as u64;
        if word(0) != 0xCAFE_DADA {
            bail!(
                "{} is not a jimage this reader knows (its first word is not 0xCAFEDADA, little-endian)",
                display_path(path)
            );
        }
        let (table, locations, strings) = (word(16), word(20), word(24));
        let index = 28 + table * 8 + locations + strings;
        if index > length {
            bail!("{}'s index runs past its end", display_path(path));
        }
        file.seek(std::io::SeekFrom::Start(0))?;
        let mut bytes = vec![0u8; index as usize];
        file.read_exact(&mut bytes)?;
        let (table, locations) = (table as usize, locations as usize);
        let offsets = 28 + table * 4;
        let (location_base, string_base) = (offsets + table * 4, offsets + table * 4 + locations);
        let string = |at: u64| -> Option<String> {
            let start = string_base.checked_add(usize::try_from(at).ok()?)?;
            let rest = bytes.get(start..)?;
            let end = rest.iter().position(|b| *b == 0)?;
            match modified_utf8(&rest[..end]).ok()? {
                JavaText::Unicode(s) | JavaText::Unpaired(s) => Some(s.into_string()),
            }
        };
        let mut classes = HashMap::new();
        for i in 0..table {
            let at = offsets + i * 4;
            let location = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
            // A location: attributes as (kind << 3 | length - 1, then `length` bytes, big-endian), until kind 0.
            let mut attributes = [0u64; 8];
            let mut p = location_base.saturating_add(location);
            while p < string_base
                && let Some(&b) = bytes.get(p)
            {
                let (kind, width) = ((b >> 3) as usize, (b & 7) as usize + 1);
                if kind == 0 || kind >= attributes.len() {
                    break;
                }
                let Some(value) = bytes.get(p + 1..p + 1 + width) else { break };
                attributes[kind] = value.iter().fold(0, |n, b| n << 8 | u64::from(*b));
                p += 1 + width;
            }
            // Kinds: 2 the folder, 3 the name, 4 the extension, 5 the offset, 6 the compressed size, 7 the size.
            if attributes[6] != 0 || string(attributes[4]).as_deref() != Some("class") {
                continue;
            }
            let (Some(parent), Some(base)) = (string(attributes[2]), string(attributes[3])) else { continue };
            let name = if parent.is_empty() { base } else { format!("{parent}/{base}") };
            classes.insert(name, (attributes[5], attributes[7] as usize));
        }
        Ok(Jimage { file, length, content: index, classes })
    }

    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        use std::io::Seek;
        let (offset, size) = *self.classes.get(name)?;
        let start = self.content.checked_add(offset)?;
        if start.checked_add(size as u64)? > self.length {
            return None;
        }
        self.file.seek(std::io::SeekFrom::Start(start)).ok()?;
        let mut bytes = vec![0u8; size];
        self.file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }
}

/// The runtime the game ships beside its jar, where the lab finds its `java` (`game::game_in`).
fn runtime_modules(jar: &Path) -> Option<std::path::PathBuf> {
    let dir = jar.parent()?;
    [dir.join("jre64/lib/modules"), dir.join("../jre64/lib/modules"), dir.join("jre/lib/modules")]
        .into_iter()
        .find(|p| p.is_file())
}

/// One class as Lua sees it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassApi {
    /// Its name in the jar (`zombie/inventory/InventoryItem`).
    pub java: String,
    /// Its supertypes' names (as `instanceof` writes them: `Outer$Inner` for a nested class), nearest first.
    pub supers: Vec<String>,
    /// The names the game's `instanceof` answers true for: its own and its supertypes', of those Kahlua exposes.
    #[serde(default)]
    pub instance_of: BTreeSet<String>,
    /// The methods an instance has.
    pub methods: BTreeSet<String>,
    /// The static methods on the table named for the class.
    pub statics: BTreeSet<String>,
    /// The static fields on that table.
    #[serde(default)]
    pub fields: BTreeSet<String>,
    /// Whether that table has `new`.
    #[serde(default)]
    pub constructible: bool,
    /// Whether every supertype was read: false when one is in neither the jar nor the runtime, so more methods may
    /// exist.
    pub checked: bool,
    /// The supertypes found nowhere, by their Java names: why a class is not checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outside: Vec<String>,
}

/// The game's Lua API.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Api {
    /// The classes the game exposes, by their names in the jar.
    pub classes: BTreeMap<String, ClassApi>,
    /// What a test may call a class: its simple name (the global Kahlua sets) and its full name with dots
    /// (`zombie.scripting.objects.ItemKey.Food`, the tables Kahlua builds), each with the classes it names. A simple
    /// name more than one exposed class has is ambiguous: which owns the global depends on the order Kahlua happens to
    /// expose them in.
    #[serde(default)]
    pub names: BTreeMap<String, Vec<String>>,
    /// The game's global functions, and the globals its Java sets (`Events`, say).
    pub globals: BTreeSet<String>,
    /// Those of the globals that are functions (`@LuaMethod(global = true)`); the rest are tables the Java sets.
    #[serde(default)]
    pub functions: BTreeSet<String>,
}

/// A class's name as the game's `instanceof` knows it (Kahlua keys its types by `Class.toString` after the last dot):
/// `InventoryItem` for `zombie/inventory/InventoryItem`, `LuaManager$GlobalObject` for a nested class.
pub fn type_name(java: &str) -> &str {
    java.rsplit('/').next().unwrap_or(java)
}

/// A class's full name with dots, as Kahlua builds its tables: `zombie.Lua.LuaManager.GlobalObject`.
pub fn dotted(java: &str) -> String {
    java.replace(['/', '$'], ".")
}

/// A class's simple name: `zombie/inventory/InventoryItem` and `zombie/Lua/LuaManager$GlobalObject` alike end in it.
pub fn simple_name(java: &str) -> &str {
    java.rsplit(['/', '$']).next().unwrap_or(java)
}

/// Class files by name, from the jar or else the game's runtime, each read once.
pub(crate) struct Loader {
    zip: zip::ZipArchive<std::io::BufReader<std::fs::File>>,
    runtime_path: Option<std::path::PathBuf>,
    runtime: Option<Jimage>,
    cache: HashMap<String, Option<std::rc::Rc<ClassFile>>>,
}

impl Loader {
    /// The classes in the game's jar, and in the runtime beside it where there is one.
    pub fn open(jar: &Path) -> Result<Loader> {
        let file = std::fs::File::open(jar).with_context(|| format!("open {}", display_path(jar)))?;
        let zip = zip::ZipArchive::new(std::io::BufReader::new(file))
            .with_context(|| format!("read {}", display_path(jar)))?;
        Ok(Loader { zip, runtime_path: runtime_modules(jar), runtime: None, cache: HashMap::new() })
    }

    fn runtime(&mut self) -> Option<&mut Jimage> {
        if let Some(path) = self.runtime_path.take() {
            self.runtime = Jimage::open(&path).ok();
        }
        self.runtime.as_mut()
    }

    pub fn has_runtime(&mut self) -> bool {
        self.runtime().is_some()
    }

    /// A class by name, or none where it cannot be had for any reason.
    pub fn class(&mut self, java: &str) -> Option<std::rc::Rc<ClassFile>> {
        self.read(java).ok().flatten()
    }

    /// A class by name: none when neither the jar nor the runtime holds it, an error when its file cannot be read.
    pub fn read(&mut self, java: &str) -> Result<Option<std::rc::Rc<ClassFile>>> {
        if let Some(found) = self.cache.get(java) {
            return Ok(found.clone());
        }
        let bytes = match self.zip.by_name(&format!("{java}.class")) {
            Ok(mut entry) => {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).with_context(|| format!("read {java}.class from the jar"))?;
                Some(bytes)
            }
            Err(zip::result::ZipError::FileNotFound) => None,
            Err(e) => return Err(e).with_context(|| format!("read {java}.class from the jar")),
        };
        let bytes = bytes.or_else(|| self.runtime().and_then(|r| r.read(java)));
        let class = match bytes {
            Some(b) => Some(std::rc::Rc::new(parse_class(&b).with_context(|| format!("read {java}.class"))?)),
            None => None,
        };
        self.cache.insert(java.to_string(), class.clone());
        Ok(class)
    }
}

impl Api {
    /// The API in the game's jar.
    pub fn read(jar: &Path) -> Result<Api> {
        let mut loader = Loader::open(jar)?;
        let exposer = loader.class("zombie/Lua/LuaManager$Exposer").context("the jar has no LuaManager$Exposer")?;
        let (roots, single) = exposed_by(&exposer, &mut loader)?;
        if roots.is_empty() {
            bail!(
                "exposeAll in the jar hands no class to setExposed: the game's exposer is not as this reader knows it"
            );
        }
        let refused = match loader.class("se/krka/kahlua/integration/expose/LuaJavaClassExposer") {
            Some(class) => refused_by(&class)?,
            None => Refused::default(),
        };
        let mut globals: BTreeSet<String> = BTreeSet::new();
        let global_object =
            loader.class("zombie/Lua/LuaManager$GlobalObject").context("the jar has no LuaManager$GlobalObject")?;
        let functions: BTreeSet<String> = global_functions(&global_object)?.into_iter().collect();
        globals.extend(functions.iter().cloned());
        // The names the game's Java rawsets into the environment: in LuaManager, LuaEventManager, and the registrars
        // LuaManager calls (`LuaHookManager.register` sets `Hook`).
        let mut registrars = vec!["zombie/Lua/LuaEventManager".to_string(), "zombie/Lua/LuaManager".to_string()];
        if let Some(manager) = loader.class("zombie/Lua/LuaManager") {
            for method in &manager.methods {
                let Some(code) = code(method) else { continue };
                for (_, step) in steps(code)? {
                    if let Step::Call(i) = step
                        && manager.method_name(i) == Some("register")
                        && let Some(owner) = manager.method_owner(i)
                        && !registrars.iter().any(|r| r == owner)
                    {
                        registrars.push(owner.to_string());
                    }
                }
            }
        }
        for class in registrars {
            if let Some(class) = loader.class(&class) {
                globals.extend(rawset_names(&class)?.into_iter().filter(|n| !n.contains(['.', ' ', '/'])));
            }
        }
        // The game's exposer exposes exactly these (its `shouldExpose` is membership of the set): what Lua sees,
        // and the names its `instanceof` knows.
        let exposed = roots;
        let object_read = loader.class("java/lang/Object").is_some();
        let mut api = Api { classes: BTreeMap::new(), names: BTreeMap::new(), globals, functions };
        let wanted: BTreeSet<&String> =
            exposed.iter().filter(|c| !refused.classes.contains(*c)).chain(single.keys()).collect();
        for java in wanted {
            let mut class_api = ClassApi { java: java.clone(), ..Default::default() };
            if exposed.contains(java) {
                class_api.instance_of.insert(type_name(java).to_string());
            }
            // Each supertype with whether it is reached through superclasses alone: Java's `getMethods` gives a class
            // its superclasses' public static methods as well as its own, but not its interfaces'.
            let mut queue = std::collections::VecDeque::from([(java.clone(), true)]);
            let mut seen = BTreeSet::new();
            while let Some((name, through_classes)) = queue.pop_front() {
                if !seen.insert(name.clone()) {
                    continue;
                }
                if name == "java/lang/Object" && !object_read {
                    let object = OBJECT_METHODS.iter().filter(|m| !refused.object_methods.contains(**m));
                    class_api.methods.extend(object.map(|m| m.to_string()));
                    continue;
                }
                let Some(class) = loader.class(&name) else {
                    class_api.outside.push(name.clone());
                    continue;
                };
                if &name != java {
                    class_api.supers.push(type_name(&name).to_string());
                    if exposed.contains(&name) {
                        class_api.instance_of.insert(type_name(&name).to_string());
                    }
                }
                for m in &class.methods {
                    let public = m.access & ACC_PUBLIC != 0;
                    if !public || annotated(&class, m, &refused.annotations) || m.name == "<clinit>" {
                        continue;
                    }
                    if m.name == "<init>" {
                        // Kahlua looks at the constructor, never at its class: an abstract class's public one too.
                        class_api.constructible |= &name == java;
                    } else if m.access & ACC_STATIC == 0 {
                        if name == "java/lang/Object" && refused.object_methods.contains(&m.name) {
                            continue;
                        }
                        class_api.methods.insert(m.name.clone());
                    } else if through_classes {
                        class_api.statics.insert(m.name.clone());
                    }
                }
                for f in &class.fields {
                    let shown = f.access & (ACC_PUBLIC | ACC_STATIC) == ACC_PUBLIC | ACC_STATIC;
                    if shown && !annotated(&class, f, &refused.annotations) {
                        class_api.fields.insert(f.name.clone());
                    }
                }
                // An interface's own superclass is Object, whose methods its `getMethods` leaves out.
                if class.access & ACC_INTERFACE == 0 {
                    queue.extend(class.super_class.iter().map(|n| (n.clone(), through_classes)));
                }
                queue.extend(class.interfaces.iter().map(|n| (n.clone(), false)));
            }
            if let Some(names) = single.get(java) {
                // Exposed a method at a time: only those, on its instances.
                class_api.methods = names.clone();
                class_api.statics.clear();
                class_api.fields.clear();
                class_api.constructible = false;
            }
            class_api.checked = class_api.outside.is_empty();
            api.names.entry(simple_name(java).to_string()).or_default().push(java.clone());
            api.names.entry(dotted(java)).or_default().push(java.clone());
            api.classes.insert(java.clone(), class_api);
        }
        Ok(api)
    }

    /// The class a test names, by its simple or dotted name: the one class, or every class the name could mean.
    pub fn class(&self, name: &str) -> std::result::Result<&ClassApi, Vec<&str>> {
        match self.names.get(name).map(Vec::as_slice) {
            Some([one]) => self.classes.get(one).ok_or_else(Vec::new),
            Some(many) => Err(many.iter().map(String::as_str).collect()),
            None => Err(Vec::new()),
        }
    }

    /// The classes not checked (by their names in the jar), and the supertypes found nowhere that leave them so.
    pub fn unchecked(&self) -> (Vec<&str>, BTreeSet<&str>) {
        let classes: Vec<&str> = self.classes.iter().filter(|(_, c)| !c.checked).map(|(n, _)| n.as_str()).collect();
        let outside = self.classes.values().flat_map(|c| c.outside.iter().map(String::as_str)).collect();
        (classes, outside)
    }

    /// Up to `most` of `names` closest to `name` by edit distance, the nearest first: what a misspelt name meant.
    pub fn closest<'a>(names: impl IntoIterator<Item = &'a String>, name: &str, most: usize) -> Vec<String> {
        let wanted = name.to_lowercase();
        let mut scored: Vec<(usize, &String)> = names
            .into_iter()
            .map(|n| (distance(&n.to_lowercase(), &wanted), n))
            .filter(|(d, _)| *d <= (wanted.chars().count() / 3).max(2))
            .collect();
        scored.sort();
        scored.into_iter().take(most).map(|(_, n)| n.clone()).collect()
    }
}

/// Levenshtein distance between two strings, by characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (previous + usize::from(ca != *cb)).min(row[j] + 1).min(row[j + 1] + 1);
            previous = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests;
