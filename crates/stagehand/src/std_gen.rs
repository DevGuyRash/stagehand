//! selene's standard library for the game, generated from the installed game itself (no JVM needed): every class the
//! game exposes to Lua (`LuaManager$Exposer.exposeAll`), every global function (`@LuaMethod(global = true)` on
//! `LuaManager$GlobalObject`), every global the game's own Lua defines, and the mod's own globals, which its files share.

use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A class file's constant pool, as far as the reading here needs it.
#[derive(Debug, Clone)]
enum Constant {
    Utf8(String),
    Class(u16),
    Integer(i32),
    String(u16),
    /// A method or interface-method reference: its name-and-type.
    Method(u16),
    NameAndType(u16),
    Other,
    /// The unusable slot after a long or a double.
    Gap,
}

struct ClassFile {
    pool: Vec<Constant>,
    methods: Vec<Member>,
}

struct Member {
    name: String,
    attributes: Vec<(String, Vec<u8>)>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> Result<u8> {
        let v = *self.bytes.get(self.at).context("class file ends early")?;
        self.at += 1;
        Ok(v)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from(self.u8()?) << 8 | u16::from(self.u8()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from(self.u16()?) << 16 | u32::from(self.u16()?))
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|e| *e <= self.bytes.len()).context("class file ends early")?;
        let s = &self.bytes[self.at..end];
        self.at = end;
        Ok(s)
    }
}

fn parse_class(bytes: &[u8]) -> Result<ClassFile> {
    let mut r = Reader { bytes, at: 0 };
    if r.u32()? != 0xCAFE_BABE {
        bail!("not a class file");
    }
    r.take(4)?;
    let count = r.u16()? as usize;
    let mut pool = vec![Constant::Other];
    while pool.len() < count {
        let tag = r.u8()?;
        let c = match tag {
            1 => {
                let n = r.u16()? as usize;
                // Modified UTF-8: plain names read the same.
                Constant::Utf8(String::from_utf8_lossy(r.take(n)?).into_owned())
            }
            3 => Constant::Integer(r.u32()? as i32),
            4 => {
                r.take(4)?;
                Constant::Other
            }
            5 | 6 => {
                r.take(8)?;
                pool.push(Constant::Other);
                Constant::Gap
            }
            7 => Constant::Class(r.u16()?),
            8 => Constant::String(r.u16()?),
            16 | 19 | 20 => {
                r.take(2)?;
                Constant::Other
            }
            10 | 11 => {
                r.take(2)?;
                Constant::Method(r.u16()?)
            }
            12 => {
                let name = r.u16()?;
                r.take(2)?;
                Constant::NameAndType(name)
            }
            9 | 17 | 18 => {
                r.take(4)?;
                Constant::Other
            }
            15 => {
                r.take(3)?;
                Constant::Other
            }
            t => bail!("unknown constant tag {t}"),
        };
        pool.push(c);
    }
    r.take(6)?;
    let interfaces = r.u16()? as usize;
    r.take(interfaces * 2)?;
    let utf8 = |pool: &Vec<Constant>, i: u16| match pool.get(i as usize) {
        Some(Constant::Utf8(s)) => s.clone(),
        _ => String::new(),
    };
    let members = |r: &mut Reader| -> Result<Vec<Member>> {
        let n = r.u16()? as usize;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            r.take(2)?;
            let name = utf8(&pool, r.u16()?);
            r.take(2)?;
            let attrs = r.u16()? as usize;
            let mut attributes = Vec::with_capacity(attrs);
            for _ in 0..attrs {
                let an = utf8(&pool, r.u16()?);
                let len = r.u32()? as usize;
                attributes.push((an, r.take(len)?.to_vec()));
            }
            out.push(Member { name, attributes });
        }
        Ok(out)
    };
    let _fields = members(&mut r)?;
    let methods = members(&mut r)?;
    Ok(ClassFile { pool, methods })
}

impl ClassFile {
    fn utf8(&self, i: u16) -> Option<&str> {
        match self.pool.get(i as usize) {
            Some(Constant::Utf8(s)) => Some(s),
            _ => None,
        }
    }

    fn class_name(&self, i: u16) -> Option<&str> {
        match self.pool.get(i as usize) {
            Some(Constant::Class(n)) => self.utf8(*n),
            _ => None,
        }
    }
}

/// The classes a method's code loads as constants (`ldc`/`ldc_w` of a class): what `exposeAll` hands to `setExposed`.
fn loaded_classes(class: &ClassFile, method: &str) -> Result<Vec<String>> {
    let m = class.methods.iter().find(|m| m.name == method).with_context(|| format!("no method {method}"))?;
    let code = &m.attributes.iter().find(|(n, _)| n == "Code").context("no code")?.1;
    let mut r = Reader { bytes: code, at: 0 };
    r.take(4)?;
    let len = r.u32()? as usize;
    let code = r.take(len)?;
    let mut out = Vec::new();
    // Every class constant the bytes could load: an ldc's index byte or an ldc_w's two, wherever they stand. A byte
    // that only looks like an ldc must still point at a class constant to count, and the exposer's code is a long run
    // of `ldc class; invoke setExposed`, so a stray match is all but impossible; each is checked to be a class.
    let mut i = 0;
    while i < code.len() {
        match code[i] {
            0x12 if i + 1 < code.len() => {
                if let Some(n) = class.class_name(u16::from(code[i + 1])) {
                    out.push(n.to_string());
                }
            }
            0x13 if i + 2 < code.len() => {
                if let Some(n) = class.class_name(u16::from(code[i + 1]) << 8 | u16::from(code[i + 2])) {
                    out.push(n.to_string());
                }
            }
            _ => {}
        }
        i += 1;
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The names a class's code stores straight into a Lua table with `rawset("<name>", ...)`: how the game's Java puts
/// globals such as `Events` into the Lua environment. A string loaded at most a few bytes before a call of a method
/// named `rawset` counts.
fn rawset_names(class: &ClassFile) -> Vec<String> {
    let string = |i: u16| match class.pool.get(i as usize) {
        Some(Constant::String(u)) => class.utf8(*u).map(str::to_string),
        _ => None,
    };
    let is_rawset = |i: u16| match class.pool.get(i as usize) {
        Some(Constant::Method(nat)) => match class.pool.get(*nat as usize) {
            Some(Constant::NameAndType(name)) => class.utf8(*name) == Some("rawset"),
            _ => false,
        },
        _ => false,
    };
    let mut out = Vec::new();
    for m in &class.methods {
        let Some((_, attr)) = m.attributes.iter().find(|(n, _)| n == "Code") else { continue };
        if attr.len() < 8 {
            continue;
        }
        let len = u32::from_be_bytes([attr[4], attr[5], attr[6], attr[7]]) as usize;
        let code = &attr[8..(8 + len).min(attr.len())];
        let mut last: Option<(usize, String)> = None;
        for i in 0..code.len() {
            match code[i] {
                0x12 if i + 1 < code.len() => {
                    if let Some(s) = string(u16::from(code[i + 1])) {
                        last = Some((i, s));
                    }
                }
                0x13 if i + 2 < code.len() => {
                    if let Some(s) = string(u16::from(code[i + 1]) << 8 | u16::from(code[i + 2])) {
                        last = Some((i, s));
                    }
                }
                0xb6..=0xb9 if i + 2 < code.len() => {
                    if is_rawset(u16::from(code[i + 1]) << 8 | u16::from(code[i + 2]))
                        && let Some((at, s)) = &last
                        && i - at <= 12
                    {
                        out.push(s.clone());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// The names of a class's `@LuaMethod(name = ..., global = true)` methods.
fn global_functions(class: &ClassFile) -> Result<Vec<String>> {
    fn skip_value(r: &mut Reader) -> Result<()> {
        match r.u8()? {
            b'e' => {
                r.take(4)?;
            }
            b'@' => skip_annotation(r)?,
            b'[' => {
                for _ in 0..r.u16()? {
                    skip_value(r)?;
                }
            }
            _ => {
                r.take(2)?;
            }
        }
        Ok(())
    }
    fn skip_annotation(r: &mut Reader) -> Result<()> {
        r.take(2)?;
        for _ in 0..r.u16()? {
            r.take(2)?;
            skip_value(r)?;
        }
        Ok(())
    }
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
                        lua_name = class.utf8(r.u16()?).map(str::to_string);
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

/// The globals Lua files define: top-level assignments to a plain name and top-level `function a...` declarations,
/// less the names a file declares `local` at its top level.
pub fn lua_globals(files: &[PathBuf]) -> BTreeSet<String> {
    use full_moon::ast::{Stmt, Var};
    let mut out = BTreeSet::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        let parsed = full_moon::parse_fallible(&text, full_moon::LuaVersion::lua51());
        if !parsed.errors().is_empty() {
            continue;
        }
        let mut locals = BTreeSet::new();
        for stmt in parsed.ast().nodes().stmts() {
            match stmt {
                Stmt::LocalAssignment(l) => {
                    for n in l.names() {
                        locals.insert(n.token().to_string());
                    }
                }
                Stmt::LocalFunction(f) => {
                    locals.insert(f.name().token().to_string());
                }
                Stmt::Assignment(a) => {
                    for v in a.variables() {
                        if let Var::Name(n) = v {
                            let name = n.token().to_string();
                            if !locals.contains(&name) {
                                out.insert(name);
                            }
                        }
                    }
                }
                Stmt::FunctionDeclaration(f) => {
                    if let Some(first) = f.name().names().iter().next() {
                        let name = first.token().to_string();
                        if !locals.contains(&name) {
                            out.insert(name);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn lua_files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "lua") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// What the generated library holds, by where it came from.
pub struct Library {
    pub exposed: Vec<String>,
    pub functions: Vec<String>,
    pub game_lua: BTreeSet<String>,
    pub mod_lua: BTreeSet<String>,
    pub yaml: String,
}

/// Build the library from the game in `game` and the mod's Lua in `mod_files`.
pub fn generate(game: &crate::game::Game, mod_files: &[PathBuf]) -> Result<Library> {
    let mut jar = zip::ZipArchive::new(std::fs::File::open(&game.jar)?)?;
    let mut read = |name: &str| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        jar.by_name(name).with_context(|| format!("{name} is not in the game's jar"))?.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let exposer = parse_class(&read("zombie/Lua/LuaManager$Exposer.class")?)?;
    let mut exposed: Vec<String> = loaded_classes(&exposer, "exposeAll")?
        .into_iter()
        .map(|n| n.rsplit(['/', '$']).next().unwrap_or(&n).to_string())
        .collect();
    exposed.sort();
    exposed.dedup();
    let globals = parse_class(&read("zombie/Lua/LuaManager$GlobalObject.class")?)?;
    let mut functions = global_functions(&globals)?;
    for class in ["zombie/Lua/LuaEventManager.class", "zombie/Lua/LuaManager.class"] {
        if let Ok(bytes) = read(class) {
            functions.extend(rawset_names(&parse_class(&bytes)?).into_iter().filter(|n| !n.contains(['.', ' ', '/'])));
        }
    }
    functions.sort();
    functions.dedup();
    let game_lua = lua_globals(&lua_files_under(&game.dir.join("media/lua")));
    let mod_lua = lua_globals(mod_files);
    let mut names: BTreeSet<&str> = BTreeSet::new();
    names.extend(exposed.iter().map(String::as_str));
    names.extend(functions.iter().map(String::as_str));
    names.extend(game_lua.iter().map(String::as_str));
    names.extend(mod_lua.iter().map(String::as_str));
    let mut yaml = String::from(
        "# Generated by `stagehand std` from the installed game: do not edit. Classes the game exposes to Lua, its\n\
         # global functions, the globals its own Lua defines, and the mod's own globals, each one free to use.\n\
         base: lua51\nname: pz\nglobals:\n\
         \x20\x20# Kahlua as the game builds it has no global `next` (found by the game's own interpreter in another mod's\n\
         \x20\x20# runs): using it fails in the game, so it fails here.\n\
         \x20\x20next:\n    removed: true\n",
    );
    for n in names {
        if n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !n.is_empty() {
            yaml.push_str(&format!("  {n}:\n    any: true\n"));
        }
    }
    Ok(Library { exposed, functions, game_lua, mod_lua, yaml })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_level_globals_are_found_and_locals_are_not() {
        let dir = std::env::temp_dir().join(format!("stagehand-std-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.lua");
        std::fs::write(&file, "Thing = {}\nfunction Thing.go() end\nlocal hidden = 1\nhidden = 2\nfunction Other:new() end\nlocal function f() end\nlocal t = {}\nt.x = 1\n").unwrap();
        let found = lua_globals(&[file]);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), ["Other", "Thing"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
