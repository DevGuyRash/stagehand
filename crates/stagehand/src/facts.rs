//! Game facts: named values read from the game's classes into a generated Lua module, and fingerprints of the engine
//! code a mod relies on, each with a note on what depends on it. Read from the installed game's jar (and the Java
//! runtime it ships), with no JVM.
//!
//! A mod's `stagehand.toml` names them under `[facts]`:
//! - `[[facts.value]]`: a value by `name` (dotted, the module's nesting), read from a `field` (`a.b.Class.FIELD`, its
//!   compile-time constant) or from a `method` (`a.b.Class.method`) as its `literal`-th numeric literal (0 the first,
//!   every overload's in turn, by descriptor). A method a value is read from is watched as well, so a game update that
//!   moves its literals stops the run rather than changing the value unseen;
//! - `[[facts.watch]]`: engine `code` (`a.b.Class.method`, all its overloads, or `a.b.Class.*`, the whole class) and a
//!   `note` of what depends on it.
//!
//! `stagehand facts` writes `module` (the values) and `fingerprints` (a hash of each watched code with its note). When
//! watched code is not as recorded (changed, or not fingerprinted yet), it stops and names it, writing nothing: read
//! that code, mend what its note names, then `--accept-engine`. Watched code the game no longer has stops every run
//! until its watch is moved or removed. `--check` writes nothing and fails when either file is not what the game and
//! `stagehand.toml` give now.
//!
//! A fingerprint is a hash of the code's instructions with what they load, call and touch (a call site's bootstrap
//! method and arguments by what they are, a lambda's body inlined), their branch targets (as instructions, not
//! offsets), their exception handlers and the method's access flags: not its line numbers, local variable names, the
//! layout of its class's constant pool or the numbers javac names lambdas by, so a rebuild of the same code keeps it.

use crate::game_api::{ClassFile, Constant, Loader, Member, code, instructions};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `[facts]` in a mod's `stagehand.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactsSection {
    /// The generated Lua module of values, from the project's root.
    #[serde(default)]
    pub module: Option<PathBuf>,
    /// The generated fingerprints file, from the project's root.
    #[serde(default)]
    pub fingerprints: Option<PathBuf>,
    #[serde(default)]
    pub value: Vec<ValueSpec>,
    #[serde(default)]
    pub watch: Vec<WatchSpec>,
}

/// One value: its name, and the field or method literal it is read from.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueSpec {
    pub name: String,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub literal: Option<usize>,
}

/// One piece of watched engine code, and what depends on it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchSpec {
    pub code: String,
    pub note: String,
}

const ACC_SYNTHETIC: u16 = 0x1000;

/// `a.b.Class.member` as the class's name in the jar and the member's name.
fn split(name: &str) -> Result<(String, &str)> {
    let (class, member) = name.rsplit_once('.').with_context(|| format!("{name} is not Class.member"))?;
    Ok((class.replace('.', "/"), member))
}

fn class_of(loader: &mut Loader, class: &str, name: &str) -> Result<std::rc::Rc<ClassFile>> {
    loader.read(class)?.with_context(|| format!("{name}: the game has no class {}", class.replace('/', ".")))
}

/// A double as Lua 5.1 reads back the same number. A negative zero is computed, since Lua's compiler folds a
/// constant -0 into an equal 0 elsewhere in the module; NaN and the infinities likewise.
fn lua_number(v: f64) -> String {
    if v.is_nan() {
        "0 / 0".into()
    } else if v.is_infinite() {
        if v > 0.0 { "math.huge".into() } else { "-math.huge".into() }
    } else if v == 0.0 && v.is_sign_negative() {
        "-1 / math.huge".into()
    } else {
        format!("{v}")
    }
}

/// A string as a Lua 5.1 literal, every byte of it ASCII so the game's Kahlua and Lua 5.1 read it alike: a control
/// character as a three-digit `\ddd`, so no digit after it can join it.
fn lua_string(s: &str) -> Result<String> {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(c),
            c if c.is_ascii() => out.push_str(&format!("\\{:03}", c as u32)),
            c => bail!("its text holds {c:?}, outside ASCII, which Lua 5.1 and the game's Kahlua read differently"),
        }
    }
    out.push('"');
    Ok(out)
}

/// A constant as a Lua literal, for a field of type `descriptor` ("" for a literal in code): a boolean as one, a float
/// as the shortest decimal that reads back as the same float (`0.72f` as `0.72`), a string quoted. A long Lua's
/// numbers cannot hold exactly is refused.
fn lua_literal(class: &ClassFile, constant: &Constant, descriptor: &str) -> Result<String> {
    Ok(match constant {
        Constant::Integer(v) if descriptor == "Z" => (*v != 0).to_string(),
        Constant::Integer(v) => v.to_string(),
        Constant::Float(bits) => {
            let v = f32::from_bits(*bits);
            if v.is_finite() && !(v == 0.0 && v.is_sign_negative()) { format!("{v}") } else { lua_number(f64::from(v)) }
        }
        Constant::Long(v) => {
            if v.unsigned_abs() > 1 << 53 {
                bail!("{v} is beyond what a Lua number holds exactly (2^53)");
            }
            v.to_string()
        }
        Constant::Double(bits) => lua_number(f64::from_bits(*bits)),
        Constant::String(u) => lua_string(class.utf8(*u).context("a string constant without its text")?)?,
        _ => bail!("its constant is not a number or a string"),
    })
}

/// A field's compile-time constant (its `ConstantValue`), as a Lua literal.
fn field_value(loader: &mut Loader, spec: &str) -> Result<String> {
    let (class_name, field) = split(spec)?;
    let class = class_of(loader, &class_name, spec)?;
    let member = class.fields.iter().find(|f| f.name == field).with_context(|| format!("{spec}: no such field"))?;
    let (_, bytes) = member.attributes.iter().find(|(n, _)| n == "ConstantValue").with_context(|| {
        format!("{spec} has no compile-time constant (it is set in code: read it as a method's literal instead)")
    })?;
    let index = u16::from(*bytes.first().context("a short ConstantValue")?) << 8
        | u16::from(*bytes.get(1).context("a short ConstantValue")?);
    let constant = class.pool.get(index as usize).context("a ConstantValue outside the pool")?;
    lua_literal(&class, constant, &member.descriptor).with_context(|| spec.to_string())
}

/// The methods of a class by this name (`*`: all of them), sorted by name then descriptor.
fn methods<'a>(class: &'a ClassFile, name: &str) -> Vec<&'a Member> {
    let mut found: Vec<&Member> = class.methods.iter().filter(|m| name == "*" || m.name == name).collect();
    found.sort_by(|a, b| (&a.name, &a.descriptor).cmp(&(&b.name, &b.descriptor)));
    found
}

/// The numeric literals a method's code loads, in order: `iconst`, `bipush`, `sipush` and the like, and the numbers
/// `ldc` loads.
fn literals(class: &ClassFile, member: &Member) -> Result<Vec<Constant>> {
    let Some(code) = code(member) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for (pc, op) in instructions(code)? {
        let literal = match op {
            0x02..=0x08 => Some(Constant::Integer(i32::from(op) - 3)),
            0x09 | 0x0a => Some(Constant::Long(i64::from(op - 0x09))),
            0x0b..=0x0d => Some(Constant::Float(f32::from(op - 0x0b).to_bits())),
            0x0e | 0x0f => Some(Constant::Double(f64::from(op - 0x0e).to_bits())),
            0x10 => Some(Constant::Integer(i32::from(code[pc + 1] as i8))),
            0x11 => Some(Constant::Integer(i32::from(i16::from_be_bytes([code[pc + 1], code[pc + 2]])))),
            0x12..=0x14 => {
                let index = if op == 0x12 {
                    u16::from(code[pc + 1])
                } else {
                    u16::from(code[pc + 1]) << 8 | u16::from(code[pc + 2])
                };
                match class.pool.get(index as usize) {
                    Some(c @ (Constant::Integer(_) | Constant::Float(_) | Constant::Long(_) | Constant::Double(_))) => {
                        Some(c.clone())
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        out.extend(literal);
    }
    Ok(out)
}

/// A method's `literal`-th numeric literal (every overload's in turn), as a Lua literal.
fn literal_value(loader: &mut Loader, spec: &str, literal: usize) -> Result<String> {
    let (class_name, method) = split(spec)?;
    let class = class_of(loader, &class_name, spec)?;
    let found = methods(&class, method);
    if found.is_empty() {
        bail!("{spec}: no such method");
    }
    let mut all = Vec::new();
    for m in found {
        all.extend(literals(&class, m)?);
    }
    let count = all.len();
    let constant =
        all.get(literal).with_context(|| format!("{spec} has {count} numeric literals, so none is {literal}"))?;
    lua_literal(&class, constant, "").with_context(|| format!("{spec}, literal {literal}"))
}

/// One method's code as text, each constant by what it is rather than where the pool keeps it. A lambda's synthetic
/// body is inlined where it is first made, and numbered by that order after it (javac names lambdas by their order in
/// the whole class, so their names are not the code's own); a dynamic constant, one value however many instructions
/// load it, is likewise given in full where it first comes and by its number after, so two loads of one constant read
/// apart from loads of two equal ones. Numbering also ends any cycle. With the game's classes at hand, an enum switch's
/// table (the `$SwitchMap$` array javac puts in a class of its own, `Outer$1`, and fills in that class's static
/// initializer) is that initializer's code, inlined where the code first reads it and numbered likewise.
struct Renderer<'a, 'l> {
    class: &'a ClassFile,
    loader: Option<&'l mut Loader>,
    /// The synthetic methods inlined so far, by name and descriptor.
    synthetic: Vec<(&'a str, &'a str)>,
    /// The dynamic constants given so far, by their place in the pool.
    constants: Vec<u16>,
    /// The classes holding switch tables inlined so far.
    maps: Vec<String>,
}

/// Text as it is where it is printable ASCII, and as `\u{hex}` elsewhere: the same on every toolchain.
fn stable_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            c => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
        }
    }
    out.push('"');
    out
}

impl<'a, 'l> Renderer<'a, 'l> {
    fn new(class: &'a ClassFile, loader: Option<&'l mut Loader>) -> Self {
        Renderer { class, loader, synthetic: Vec::new(), constants: Vec::new(), maps: Vec::new() }
    }

    fn name_and_type(&self, nat: u16) -> String {
        match self.class.pool.get(nat as usize) {
            Some(Constant::NameAndType(name, descriptor)) => {
                format!("{}:{}", self.class.utf8(*name).unwrap_or("?"), self.class.utf8(*descriptor).unwrap_or("?"))
            }
            _ => "?".to_string(),
        }
    }

    fn reference(&mut self, index: u16) -> Result<String> {
        let class = self.class;
        Ok(match class.pool.get(index as usize) {
            Some(Constant::Method(owner, n) | Constant::Field(owner, n)) => {
                format!("{}.{}", class.class_name(*owner).unwrap_or("?"), self.name_and_type(*n))
            }
            Some(Constant::Class(_)) => format!("c:{}", class.class_name(index).unwrap_or("?")),
            Some(Constant::InvokeDynamic(bootstrap, n)) => {
                format!("dyn:{} {}", self.name_and_type(*n), self.bootstrap(*bootstrap)?)
            }
            Some(Constant::Dynamic(bootstrap, n)) => match self.constants.iter().position(|c| *c == index) {
                Some(k) => format!("cd#{k}"),
                None => {
                    self.constants.push(index);
                    let k = self.constants.len() - 1;
                    format!("cd#{k}:{} {}", self.name_and_type(*n), self.bootstrap(*bootstrap)?)
                }
            },
            Some(Constant::MethodType(d)) => format!("mt:{}", class.utf8(*d).unwrap_or("?")),
            Some(Constant::MethodHandle(kind, r)) => self.handle(*kind, *r)?,
            Some(Constant::Integer(v)) => format!("i:{v}"),
            Some(Constant::Float(bits)) => format!("f:{bits:08x}"),
            Some(Constant::Long(v)) => format!("l:{v}"),
            Some(Constant::Double(bits)) => format!("d:{bits:016x}"),
            Some(Constant::String(u)) => format!("s:{}", stable_text(class.utf8(*u).unwrap_or("?"))),
            _ => format!("?{index}"),
        })
    }

    /// A `getstatic`'s field; an enum switch's table with the code that fills it.
    fn get_static(&mut self, index: u16) -> Result<String> {
        let class = self.class;
        if let Some(Constant::Field(owner, nat)) = class.pool.get(index as usize)
            && let Some(Constant::NameAndType(name, _)) = class.pool.get(*nat as usize)
            && let Some(field) = class.utf8(*name).filter(|n| n.starts_with("$SwitchMap$"))
            && let Some(owner) = class.class_name(*owner).filter(|o| *o != class.name)
            && let Some(loader) = self.loader.as_deref_mut()
        {
            if let Some(k) = self.maps.iter().position(|m| m == owner) {
                return Ok(format!("<switchmap #{k}>.{field}"));
            }
            self.maps.push(owner.to_string());
            let k = self.maps.len() - 1;
            let map = loader
                .read(owner)?
                .with_context(|| format!("{owner}, whose {field} the code reads, is not in the game"))?;
            let filled = match map.methods.iter().find(|m| m.name == "<clinit>") {
                Some(m) => Renderer::new(&map, None).body(m).with_context(|| format!("{owner}'s switch tables"))?,
                None => String::new(),
            };
            // The class is named by javac's count of the outer class's nested classes: by its number here instead.
            let filled = filled.replace(&format!("{owner}."), "<switchmap>.");
            return Ok(format!("<switchmap #{k}>.{field} {{{}}}", filled.trim_end().replace('\n', "; ")));
        }
        self.reference(index)
    }

    /// A call site's or dynamic constant's bootstrap: its method handle and static arguments, by what they are (a
    /// string concatenation's recipe, a lambda's target), not by the entry's place in the class's table.
    fn bootstrap(&mut self, index: u16) -> Result<String> {
        let Some((handle, args)) = self.class.bootstrap.get(index as usize) else {
            return Ok(format!("?bootstrap{index}"));
        };
        // A bootstrap's handle is a method handle and its arguments are constants an `ldc` could load (JVMS 4.7.23):
        // anything else is a broken class, and could name the call site being rendered.
        if !matches!(self.class.pool.get(*handle as usize), Some(Constant::MethodHandle(..))) {
            bail!("bootstrap {index}'s handle is not a method handle");
        }
        for a in args {
            if !matches!(
                self.class.pool.get(*a as usize),
                Some(
                    Constant::Integer(_)
                        | Constant::Float(_)
                        | Constant::Long(_)
                        | Constant::Double(_)
                        | Constant::Class(_)
                        | Constant::String(_)
                        | Constant::MethodHandle(..)
                        | Constant::MethodType(_)
                        | Constant::Dynamic(..)
                )
            ) {
                bail!("bootstrap {index} has an argument that is not a loadable constant");
            }
        }
        let handle = self.reference(*handle)?;
        let args = args.iter().map(|a| self.reference(*a)).collect::<Result<Vec<String>>>()?;
        Ok(format!("{handle}[{}]", args.join(", ")))
    }

    /// A method handle: its kind and the field or method it names; a synthetic method of the class itself by its code.
    fn handle(&mut self, kind: u8, target: u16) -> Result<String> {
        let class = self.class;
        let Some(Constant::Method(owner, nat) | Constant::Field(owner, nat)) = class.pool.get(target as usize) else {
            return Ok(format!("mh:{kind}:?"));
        };
        if class.class_name(*owner) == Some(class.name.as_str())
            && let Some(Constant::NameAndType(name, descriptor)) = class.pool.get(*nat as usize)
            && let Some(m) = class.methods.iter().find(|m| {
                m.access & ACC_SYNTHETIC != 0
                    && Some(m.name.as_str()) == class.utf8(*name)
                    && Some(m.descriptor.as_str()) == class.utf8(*descriptor)
            })
        {
            let key = (m.name.as_str(), m.descriptor.as_str());
            if let Some(k) = self.synthetic.iter().position(|s| *s == key) {
                return Ok(format!("mh:{kind}:<synthetic #{k}>"));
            }
            self.synthetic.push(key);
            let k = self.synthetic.len() - 1;
            let inlined = self.body(m).with_context(|| format!("{}, inlined", m.name))?;
            return Ok(format!(
                "mh:{kind}:<synthetic #{k}>:{} {:04x} {{{}}}",
                m.descriptor,
                m.access,
                inlined.trim_end().replace('\n', "; ")
            ));
        }
        Ok(format!("mh:{kind}:{}", self.reference(target)?))
    }

    /// A method's code: each instruction with its operands resolved and its branch targets as instruction numbers,
    /// then its exception handlers by instruction, with the type each catches.
    fn body(&mut self, member: &Member) -> Result<String> {
        let mut out = String::new();
        let Some((_, attribute)) = member.attributes.iter().find(|(n, _)| n == "Code") else {
            return Ok(out);
        };
        let code = code(member).context("a short Code attribute")?;
        let list = instructions(code)?;
        let index: BTreeMap<usize, usize> = list.iter().enumerate().map(|(i, (pc, _))| (*pc, i)).collect();
        let target = |pc: usize, offset: i64| -> Result<usize> {
            let at = usize::try_from(pc as i64 + offset).context("a branch before the code")?;
            index.get(&at).copied().context("a branch into the middle of an instruction")
        };
        let byte = |at: usize| code[at];
        let word = |at: usize| u16::from(code[at]) << 8 | u16::from(code[at + 1]);
        let int = |at: usize| i32::from_be_bytes([code[at], code[at + 1], code[at + 2], code[at + 3]]);
        for &(pc, op) in &list {
            // `ldc` and `ldc_w` differ only by where the pool keeps the constant, and `goto_w` and `jsr_w` from
            // `goto` and `jsr` only by how far the code reaches: each pair is shown as one.
            let shown = match op {
                0x12 => 0x13,
                0xc8 => 0xa7,
                0xc9 => 0xa8,
                op => op,
            };
            let operands = match op {
                0x10 => (byte(pc + 1) as i8).to_string(),
                0x11 => (word(pc + 1) as i16).to_string(),
                0x12 => self.reference(u16::from(byte(pc + 1)))?,
                0xb2 => self.get_static(word(pc + 1))?,
                0x13 | 0x14 | 0xb3..=0xb8 | 0xba | 0xbb | 0xbd | 0xc0 | 0xc1 => self.reference(word(pc + 1))?,
                0xb9 | 0xc5 => format!("{} {}", self.reference(word(pc + 1))?, byte(pc + 3)),
                0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => byte(pc + 1).to_string(),
                0x84 => format!("{} {}", byte(pc + 1), byte(pc + 2) as i8),
                0x99..=0xa8 | 0xc6 | 0xc7 => format!("@{}", target(pc, i64::from(word(pc + 1) as i16))?),
                0xc8 | 0xc9 => format!("@{}", target(pc, i64::from(int(pc + 1)))?),
                0xc4 => {
                    let inner = byte(pc + 1);
                    if inner == 0x84 {
                        format!("{inner:02x} {} {}", word(pc + 2), word(pc + 4) as i16)
                    } else {
                        format!("{inner:02x} {}", word(pc + 2))
                    }
                }
                0xaa => {
                    let base = (pc + 4) & !3;
                    let (default, low, high) = (int(base), int(base + 4), int(base + 8));
                    let mut text = format!("default @{} {low}..{high}", target(pc, i64::from(default))?);
                    for (n, _) in (low..=high).enumerate() {
                        text.push_str(&format!(" @{}", target(pc, i64::from(int(base + 12 + n * 4)))?));
                    }
                    text
                }
                0xab => {
                    let base = (pc + 4) & !3;
                    let (default, pairs) = (int(base), int(base + 4) as usize);
                    let mut text = format!("default @{}", target(pc, i64::from(default))?);
                    for n in 0..pairs {
                        let at = base + 8 + n * 8;
                        text.push_str(&format!(" {}:@{}", int(at), target(pc, i64::from(int(at + 4)))?));
                    }
                    text
                }
                _ => String::new(),
            };
            out.push_str(format!("{shown:02x} {operands}").trim_end());
            out.push('\n');
        }
        // The exception table follows the code.
        let after = 8 + code.len();
        let count = attribute.get(after..after + 2).context("a Code attribute without its exception table")?;
        let count = (u16::from(count[0]) << 8 | u16::from(count[1])) as usize;
        for n in 0..count {
            let at = after + 2 + n * 8;
            let entry = attribute.get(at..at + 8).context("a short exception table")?;
            let pcs = [0, 2, 4].map(|i| (u16::from(entry[i]) << 8 | u16::from(entry[i + 1])) as usize);
            // A handler's range ends after its last instruction, which may be the code's end.
            let at = |pc: usize, end: bool| match index.get(&pc) {
                Some(i) => Ok(*i),
                None if end && pc == code.len() => Ok(list.len()),
                None => bail!("an exception handler at pc {pc}, inside an instruction"),
            };
            let (start, end, handler) = (at(pcs[0], false)?, at(pcs[1], true)?, at(pcs[2], false)?);
            let caught = u16::from(entry[6]) << 8 | u16::from(entry[7]);
            let kind = if caught == 0 {
                "any".to_string()
            } else {
                format!("c:{}", self.class.class_name(caught).unwrap_or("?"))
            };
            out.push_str(&format!("try @{start}..@{end} @{handler} {kind}\n"));
        }
        Ok(out)
    }
}

/// A method as text: its name, descriptor and access flags, then its code. What its fingerprint hashes.
#[cfg(test)]
fn render(class: &ClassFile, member: &Member) -> Result<String> {
    render_in(class, member, None)
}

/// A method as text, with the game's classes at hand for the switch tables its code reads.
fn render_in(class: &ClassFile, member: &Member, loader: Option<&mut Loader>) -> Result<String> {
    let code = Renderer::new(class, loader).body(member)?;
    Ok(format!("{}{} {:04x}\n{code}", member.name, member.descriptor, member.access))
}

/// The fingerprint of watched code: twelve hex digits of a hash of every method it names, rendered. None when the
/// game has no such class or method.
fn fingerprint(loader: &mut Loader, spec: &str) -> Result<Option<String>> {
    let (class_name, member) = split(spec)?;
    let Some(class) = loader.read(&class_name)? else { return Ok(None) };
    let found = methods(&class, member);
    if found.is_empty() {
        return Ok(None);
    }
    let mut text = String::new();
    // A whole class's synthetic methods come after its own, without their names (which javac numbers through the
    // class) and in the order of their code.
    let mut synthetic = Vec::new();
    for m in found {
        let rendered = render_in(&class, m, Some(loader)).with_context(|| format!("{spec}: {}", m.name))?;
        if member == "*" && m.access & ACC_SYNTHETIC != 0 {
            synthetic.push(rendered.replacen(&m.name, "<synthetic>", 1));
        } else {
            text.push_str(&rendered);
        }
    }
    synthetic.sort();
    text.extend(synthetic);
    let digest = Sha256::digest(text.as_bytes());
    Ok(Some(digest.iter().take(6).map(|b| format!("{b:02x}")).collect()))
}

/// Lua 5.1's reserved words, which a table's key must quote.
const RESERVED: [&str; 21] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "until", "while",
];

/// The values module, from the values read (name, Lua literal, where it was read). A name inside another value's, or
/// given twice, is refused.
fn module_text(values: &[(String, String, String)]) -> Result<String> {
    #[derive(Default)]
    struct Node {
        value: Option<(String, String)>,
        children: BTreeMap<String, Node>,
    }
    let mut root = Node::default();
    for (name, literal, source) in values {
        lua_string(name).with_context(|| format!("the facts value name {name:?}"))?;
        let mut node = &mut root;
        for part in name.split('.') {
            if part.is_empty() {
                bail!("the facts value {name:?} has an empty part in its name");
            }
            if node.value.is_some() {
                bail!("the facts value {name} is inside another value");
            }
            node = node.children.entry(part.to_string()).or_default();
        }
        if node.value.is_some() || !node.children.is_empty() {
            bail!("the facts value {name} is named twice, or other values are inside it");
        }
        node.value = Some((literal.clone(), source.clone()));
    }
    fn key(name: &str) -> String {
        let plain = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !RESERVED.contains(&name);
        if plain { name.to_string() } else { format!("[{}]", lua_string(name).unwrap_or_default()) }
    }
    fn write(node: &Node, depth: usize, out: &mut String) {
        let pad = "    ".repeat(depth);
        for (name, child) in &node.children {
            match &child.value {
                Some((literal, source)) => out.push_str(&format!("{pad}{} = {literal}, -- {source}\n", key(name))),
                None => {
                    out.push_str(&format!("{pad}{} = {{\n", key(name)));
                    write(child, depth + 1, out);
                    out.push_str(&format!("{pad}}},\n"));
                }
            }
        }
    }
    let mut out = String::from(
        "-- Generated by `stagehand facts` from the game's classes: do not edit. Each value is named in stagehand.toml's\n\
         -- [facts] and read from the field or method literal its comment names.\nreturn {\n",
    );
    write(&root, 1, &mut out);
    out.push_str("}\n");
    Ok(out)
}

const FINGERPRINTS_HEADER: &str = "\
# Generated by `stagehand facts` from the game's code: do not edit. A fingerprint of each piece of engine code the mod
# relies on (a method with all its overloads, or a class's every method as Class.*, and every method a value is read
# from): a hash of its instructions with what they load, call and touch, not its line numbers. When a game update
# changes one, `stagehand facts` stops and names it: read that code, mend what its note names, then accept with
# `stagehand facts --accept-engine`.
";

/// The fingerprints file's entries: code to its hash.
fn read_fingerprints(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            Some((parts.next()?.to_string(), parts.next()?.to_string()))
        })
        .collect()
}

/// The code to fingerprint, each with its note: the watches `[facts]` names, then every method a value is read from
/// that none of them names.
fn watches(section: &FactsSection) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    for w in &section.watch {
        if w.code.is_empty() || w.code.chars().any(char::is_whitespace) {
            bail!("[[facts.watch]] {:?}: code is a.b.Class.method, without spaces", w.code);
        }
        if w.note.chars().any(char::is_control) {
            bail!("[[facts.watch]] {}: a note is one line", w.code);
        }
        if out.iter().any(|(code, _)| *code == w.code) {
            bail!("[[facts.watch]] {} is watched twice", w.code);
        }
        out.push((w.code.clone(), w.note.clone()));
    }
    let explicit = out.len();
    for v in &section.value {
        if v.name.chars().any(char::is_control) {
            bail!("[[facts.value]] {:?}: a name is one line", v.name);
        }
        let (Some(method), Some(n)) = (&v.method, v.literal) else { continue };
        let read = format!("{} (literal {n})", v.name);
        match out.iter().position(|(code, _)| code == method) {
            Some(i) if i < explicit => {}
            Some(i) => out[i].1.push_str(&format!(", {read}")),
            None => out.push((method.clone(), format!("the facts values read from its literals: {read}"))),
        }
    }
    Ok(out)
}

/// What a facts run was asked for.
#[derive(Debug, Clone)]
pub struct Options {
    pub root: PathBuf,
    pub game: Option<PathBuf>,
    pub check: bool,
    pub accept: bool,
}

/// How a facts run ended.
#[derive(Debug)]
pub enum Ended {
    /// Everything is as the game gives it (and, unless checking, written).
    Done(Vec<String>),
    /// Code changed, or (checking) a file is not what the game gives: each said.
    Differs(Vec<String>),
    /// No install to read.
    NotRun(String),
}

/// Read the facts `[facts]` names from the installed game, and write, check or accept them.
pub fn run(o: &Options) -> Result<Ended> {
    let project = crate::package::Project::read(&o.root)?;
    let Some(section) = project.facts else {
        bail!("{} has no [facts] section", o.root.join("stagehand.toml").display());
    };
    if !section.value.is_empty() && section.module.is_none() {
        bail!("[facts] reads values but names no `module` to write them to");
    }
    if section.module.is_some() && section.module == section.fingerprints {
        bail!("[facts] names one file for both its module and its fingerprints");
    }
    let watches = watches(&section)?;
    if !watches.is_empty() && section.fingerprints.is_none() {
        bail!(
            "[facts] watches code (its [[facts.watch]], or the methods its values are read from) but names no \
             `fingerprints` file to keep their fingerprints in"
        );
    }
    let jar = match crate::lua::game_jar(o.game.as_deref()) {
        Ok(jar) => jar,
        Err(e) => return Ok(Ended::NotRun(format!("the facts need the game's install: {e:#}"))),
    };
    let mut loader = Loader::open(&jar)?;
    let mut values = Vec::new();
    for spec in &section.value {
        let (literal, source) = match (&spec.field, &spec.method, spec.literal) {
            (Some(field), None, None) => (field_value(&mut loader, field)?, field.clone()),
            (None, Some(method), Some(n)) => (literal_value(&mut loader, method, n)?, format!("{method}, literal {n}")),
            _ => bail!("[[facts.value]] {}: give a field, or a method and its literal", spec.name),
        };
        values.push((spec.name.clone(), literal, source));
    }
    let module = match &section.module {
        Some(path) => Some((o.root.join(path), module_text(&values)?)),
        None => None,
    };
    let mut prints = Vec::new();
    let mut gone = Vec::new();
    for (code, note) in &watches {
        match fingerprint(&mut loader, code)? {
            Some(hash) => prints.push((code.clone(), hash, note.clone())),
            None if loader.has_runtime() => gone.push(format!("{code} is gone from the game: {note}")),
            None => gone.push(format!(
                "{code} is not in the game's jar, and the install has no Java runtime beside it to look in: {note}"
            )),
        }
    }
    let fingerprints = section.fingerprints.as_ref().map(|path| {
        let mut text = FINGERPRINTS_HEADER.to_string();
        for (code, hash, note) in &prints {
            text.push_str(&format!("{code} {hash}  {note}\n"));
        }
        (o.root.join(path), text)
    });

    let recorded = match &fingerprints {
        Some((path, _)) => match std::fs::read_to_string(path) {
            Ok(text) => read_fingerprints(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        },
        None => BTreeMap::new(),
    };
    let mut changed = Vec::new();
    for (code, hash, note) in &prints {
        match recorded.get(code) {
            Some(old) if old == hash => {}
            Some(old) => changed.push(format!("{code} changed ({old} -> {hash}): {note}")),
            None => changed.push(format!("{code} is not fingerprinted yet: {note}")),
        }
    }
    // A checkout may have turned the files' line ends into CRLF.
    let same = |path: &Path, text: &str| std::fs::read_to_string(path).is_ok_and(|t| t.replace("\r\n", "\n") == text);
    if o.check {
        let mut differs = gone;
        differs.extend(changed);
        for code in
            recorded.keys().filter(|c| !prints.iter().any(|(p, _, _)| p == *c) && !watches.iter().any(|(w, _)| w == *c))
        {
            differs.push(format!("{code} is fingerprinted but no longer watched"));
        }
        if let Some((path, text)) = &module
            && !same(path, text)
        {
            differs.push(format!("{} is not what the game gives now: run `stagehand facts`", path.display()));
        }
        // Every hash as recorded, but the file otherwise not as written (a note changed, an entry reordered).
        if differs.is_empty()
            && let Some((path, text)) = &fingerprints
            && !same(path, text)
        {
            differs.push(format!("{} is not what stagehand.toml gives now: run `stagehand facts`", path.display()));
        }
        return Ok(if differs.is_empty() {
            Ended::Done(vec![format!(
                "facts: {} values and {} fingerprints are what the game gives",
                values.len(),
                prints.len()
            )])
        } else {
            Ended::Differs(differs)
        });
    }
    if !gone.is_empty() {
        let mut differs = gone;
        differs.extend(changed);
        differs
            .push("nothing written: mend what each note names, then move or remove its watch in stagehand.toml".into());
        return Ok(Ended::Differs(differs));
    }
    if !changed.is_empty() && !o.accept {
        changed.push(
            "nothing written: read the code each names, mend what its note names, then `stagehand facts --accept-engine`"
                .into(),
        );
        return Ok(Ended::Differs(changed));
    }
    // The fingerprints first: should the module's write then fail, the next run has no code to accept and writes it.
    let mut said = Vec::new();
    for (path, text) in fingerprints.iter().chain(module.iter()) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::lua::write_whole(path, text)?;
        said.push(format!("facts: wrote {}", path.display()));
    }
    said.extend(changed.into_iter().map(|c| format!("facts: accepted {c}")));
    said.push(format!("facts: {} values, {} fingerprints, from {}", values.len(), prints.len(), jar.display()));
    Ok(Ended::Done(said))
}

#[cfg(test)]
mod tests;
