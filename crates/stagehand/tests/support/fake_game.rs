//! A fake install for tests where no game is: a `projectzomboid.jar` of hand-made class files and a Java runtime's
//! `lib/modules` (a jimage) holding classes the jar does not. The jar holds what `game_api` reads the game's rules
//! from: the exposer (`setExposed` calls, and a `getMethod`/`exposeMethod` pair), Kahlua's own exposer (the annotation
//! it checks, its set of `Object` method names and its set of refused classes), the global functions and a `rawset`
//! of a global. Shared by the library's tests and the command's (`#[path]`), so both read the same fake game.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

pub const PUBLIC: u16 = 0x0001;
pub const PRIVATE: u16 = 0x0002;
pub const PROTECTED: u16 = 0x0004;
pub const STATIC: u16 = 0x0008;
pub const FINAL: u16 = 0x0010;
pub const INTERFACE: u16 = 0x0200;
pub const ABSTRACT: u16 = 0x0400;
pub const SYNTHETIC: u16 = 0x1000;

/// The annotation the fake Kahlua exposer checks, as the game's checks `zombie.HiddenFromLua`.
pub const HIDDEN: &str = "zombie/HiddenFromLua";

/// A class to write: its access, name, superclass, interfaces, fields and methods (access, name, descriptor, hidden).
pub struct Class {
    pub access: u16,
    pub name: &'static str,
    pub super_class: Option<&'static str>,
    pub interfaces: Vec<&'static str>,
    pub fields: Vec<(u16, &'static str, &'static str, bool)>,
    pub methods: Vec<(u16, &'static str, &'static str, bool)>,
}

/// A method or field with the plain descriptor `()V`, not hidden.
pub fn m(access: u16, name: &'static str) -> (u16, &'static str, &'static str, bool) {
    (access, name, "()V", false)
}

#[derive(Default)]
struct Pool {
    bytes: Vec<u8>,
    count: u16,
    utf8: HashMap<String, u16>,
    class: HashMap<String, u16>,
}

impl Pool {
    fn add(&mut self, bytes: &[u8]) -> u16 {
        self.count += 1;
        self.bytes.extend(bytes);
        self.count
    }
    fn utf8(&mut self, s: &str) -> u16 {
        if let Some(i) = self.utf8.get(s) {
            return *i;
        }
        let mut bytes = vec![1];
        bytes.extend((s.len() as u16).to_be_bytes());
        bytes.extend(s.as_bytes());
        let i = self.add(&bytes);
        self.utf8.insert(s.to_string(), i);
        i
    }
    fn class(&mut self, s: &str) -> u16 {
        if let Some(i) = self.class.get(s) {
            return *i;
        }
        let name = self.utf8(s);
        let mut bytes = vec![7];
        bytes.extend(name.to_be_bytes());
        let i = self.add(&bytes);
        self.class.insert(s.to_string(), i);
        i
    }
    fn string(&mut self, s: &str) -> u16 {
        let text = self.utf8(s);
        let mut bytes = vec![8];
        bytes.extend(text.to_be_bytes());
        self.add(&bytes)
    }
    /// A long, which takes two slots of the pool.
    fn long(&mut self, v: i64) -> u16 {
        let mut bytes = vec![5];
        bytes.extend(v.to_be_bytes());
        let i = self.add(&bytes);
        self.count += 1;
        i
    }
    fn integer(&mut self, v: i32) -> u16 {
        let mut bytes = vec![3];
        bytes.extend(v.to_be_bytes());
        self.add(&bytes)
    }
    /// A field reference: `owner.name`, a boolean.
    fn field(&mut self, owner: &str, name: &str) -> u16 {
        let (owner, name, descriptor) = (self.class(owner), self.utf8(name), self.utf8("Z"));
        let mut nat = vec![12];
        nat.extend(name.to_be_bytes());
        nat.extend(descriptor.to_be_bytes());
        let nat = self.add(&nat);
        let mut bytes = vec![9];
        bytes.extend(owner.to_be_bytes());
        bytes.extend(nat.to_be_bytes());
        self.add(&bytes)
    }
    /// A method reference: `owner.name` with a `()V` descriptor (the reader looks only at the name).
    fn method(&mut self, owner: &str, name: &str) -> u16 {
        let (owner, name, descriptor) = (self.class(owner), self.utf8(name), self.utf8("()V"));
        let mut nat = vec![12];
        nat.extend(name.to_be_bytes());
        nat.extend(descriptor.to_be_bytes());
        let nat = self.add(&nat);
        let mut bytes = vec![10];
        bytes.extend(owner.to_be_bytes());
        bytes.extend(nat.to_be_bytes());
        self.add(&bytes)
    }
}

/// One member: access, name, descriptor, attributes (name, bytes).
type Member = (u16, u16, u16, Vec<(u16, Vec<u8>)>);

fn hidden_annotation(pool: &mut Pool) -> (u16, Vec<u8>) {
    let attribute = pool.utf8("RuntimeVisibleAnnotations");
    let kind = pool.utf8(&format!("L{HIDDEN};"));
    let mut bytes = vec![0, 1];
    bytes.extend(kind.to_be_bytes());
    bytes.extend(0u16.to_be_bytes());
    (attribute, bytes)
}

fn code_attribute(pool: &mut Pool, code: &[u8]) -> (u16, Vec<u8>) {
    let name = pool.utf8("Code");
    let mut bytes = vec![0, 4, 0, 1];
    bytes.extend((code.len() as u32).to_be_bytes());
    bytes.extend(code);
    bytes.extend([0, 0, 0, 0]);
    (name, bytes)
}

fn write_class(
    pool: Pool,
    access: u16,
    this: u16,
    super_class: u16,
    interfaces: &[u16],
    fields: &[Member],
    methods: &[Member],
) -> Vec<u8> {
    let mut out = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61];
    out.extend((pool.count + 1).to_be_bytes());
    out.extend(&pool.bytes);
    out.extend(access.to_be_bytes());
    out.extend(this.to_be_bytes());
    out.extend(super_class.to_be_bytes());
    out.extend((interfaces.len() as u16).to_be_bytes());
    for i in interfaces {
        out.extend(i.to_be_bytes());
    }
    for members in [fields, methods] {
        out.extend((members.len() as u16).to_be_bytes());
        for (access, name, descriptor, attributes) in members {
            out.extend(access.to_be_bytes());
            out.extend(name.to_be_bytes());
            out.extend(descriptor.to_be_bytes());
            out.extend((attributes.len() as u16).to_be_bytes());
            for (attribute, bytes) in attributes {
                out.extend(attribute.to_be_bytes());
                out.extend((bytes.len() as u32).to_be_bytes());
                out.extend(bytes);
            }
        }
    }
    out.extend(0u16.to_be_bytes());
    out
}

/// A class file for `class`.
pub fn class_file(class: &Class) -> Vec<u8> {
    let mut pool = Pool::default();
    // Every fake class's pool begins with a long, whose second slot the reader must pass over.
    pool.long(1);
    let this = pool.class(class.name);
    let super_class = class.super_class.map(|s| pool.class(s)).unwrap_or(0);
    let interfaces: Vec<u16> = class.interfaces.iter().map(|i| pool.class(i)).collect();
    let mut member = |(access, name, descriptor, hidden): &(u16, &str, &str, bool)| -> Member {
        let attributes = if *hidden { vec![hidden_annotation(&mut pool)] } else { Vec::new() };
        (*access, pool.utf8(name), pool.utf8(descriptor), attributes)
    };
    let fields: Vec<Member> = class.fields.iter().map(&mut member).collect();
    let methods: Vec<Member> = class.methods.iter().map(&mut member).collect();
    write_class(pool, class.access, this, super_class, &interfaces, &fields, &methods)
}

/// `zombie/Lua/LuaManager$Exposer`: `exposeAll` hands each of `exposed` to `setExposed` (the first with `ldc`, the rest
/// with `ldc_w`), hands itself to each of `helpers`' static `setExposed`, and exposes each of `single`'s methods with
/// `getMethod` then `exposeMethod`, as the game's does.
pub fn exposer(exposed: &[&str], helpers: &[&str], single: &[(&str, &str)], debug_only: &[&str]) -> Vec<u8> {
    let mut pool = Pool::default();
    let this = pool.class("zombie/Lua/LuaManager$Exposer");
    let object = pool.class("java/lang/Object");
    let set_exposed = pool.method("zombie/Lua/LuaManager$Exposer", "setExposed");
    let get_method = pool.method("java/lang/Class", "getMethod");
    let expose_method = pool.method("se/krka/kahlua/integration/expose/LuaJavaClassExposer", "exposeMethod");
    let mut code = Vec::new();
    for (n, class) in exposed.iter().enumerate() {
        let c = pool.class(class);
        code.push(0x2a); // aload_0
        if n == 0 && c < 256 {
            code.extend([0x12, c as u8]); // ldc
        } else {
            code.push(0x13); // ldc_w
            code.extend(c.to_be_bytes());
        }
        code.push(0xb6); // invokevirtual setExposed
        code.extend(set_exposed.to_be_bytes());
    }
    // `if (Core.debug) { setExposed(...) }`: getstatic, then ifeq past the guarded calls.
    if !debug_only.is_empty() {
        let debug = pool.field("zombie/core/Core", "debug");
        let mut guarded = Vec::new();
        for class in debug_only {
            let c = pool.class(class);
            guarded.extend([0x2a, 0x13]);
            guarded.extend(c.to_be_bytes());
            guarded.push(0xb6);
            guarded.extend(set_exposed.to_be_bytes());
        }
        code.push(0xb2);
        code.extend(debug.to_be_bytes());
        code.push(0x99);
        code.extend(((guarded.len() + 3) as i16).to_be_bytes());
        code.extend(guarded);
    }
    for helper in helpers {
        let call = pool.method(helper, "setExposed");
        code.push(0x2a);
        code.push(0xb8); // invokestatic <helper>.setExposed(exposer)
        code.extend(call.to_be_bytes());
    }
    for (class, method) in single {
        let (c, m) = (pool.class(class), pool.string(method));
        code.push(0x2a);
        code.push(0x13);
        code.extend(c.to_be_bytes());
        code.push(0x13);
        code.extend(m.to_be_bytes());
        code.extend([0x03, 0xbd]); // iconst_0; anewarray
        code.extend(pool.class("java/lang/Class").to_be_bytes());
        code.push(0xb6); // invokevirtual getMethod
        code.extend(get_method.to_be_bytes());
        code.extend([0x2a, 0x5f]); // aload_0; swap
        code.push(0xb6); // invokevirtual exposeMethod
        code.extend(expose_method.to_be_bytes());
    }
    code.push(0xb1);
    let (name, descriptor) = (pool.utf8("exposeAll"), pool.utf8("()V"));
    let attribute = code_attribute(&mut pool, &code);
    write_class(pool, PUBLIC, this, object, &[], &[], &[(PUBLIC, name, descriptor, vec![attribute])])
}

/// A class whose static `setExposed(exposer)` hands each of `exposed` to the exposer's `setExposed`, as the game's
/// helpers (`UIWorldMap.setExposed`) do.
pub fn helper(name: &str, exposed: &[&str]) -> Vec<u8> {
    let mut pool = Pool::default();
    let this = pool.class(name);
    let object = pool.class("java/lang/Object");
    let set_exposed = pool.method("zombie/Lua/LuaManager$Exposer", "setExposed");
    let mut code = Vec::new();
    for class in exposed {
        let c = pool.class(class);
        code.extend([0x2a, 0x13]);
        code.extend(c.to_be_bytes());
        code.push(0xb6);
        code.extend(set_exposed.to_be_bytes());
    }
    code.push(0xb1);
    let (method, descriptor) = (pool.utf8("setExposed"), pool.utf8("(Lzombie/Lua/LuaManager$Exposer;)V"));
    let attribute = code_attribute(&mut pool, &code);
    write_class(pool, PUBLIC, this, object, &[], &[], &[(PUBLIC | STATIC, method, descriptor, vec![attribute])])
}

/// Kahlua's `LuaJavaClassExposer`: `exposeMethods` checks `HIDDEN` with `isAnnotationPresent`; its static initializer
/// builds a set of `Object`'s method names (`refused_methods`) and a set of classes it refuses (`refused_classes`).
pub fn lua_exposer(refused_methods: &[&str], refused_classes: &[&str]) -> Vec<u8> {
    let mut pool = Pool::default();
    let this = pool.class("se/krka/kahlua/integration/expose/LuaJavaClassExposer");
    let object = pool.class("java/lang/Object");
    let present = pool.method("java/lang/reflect/Method", "isAnnotationPresent");
    let of = pool.method("java/util/Set", "of");
    let hidden = pool.class(HIDDEN);
    let mut check = vec![0x2b, 0x13]; // aload_1; ldc_w HIDDEN
    check.extend(hidden.to_be_bytes());
    check.push(0xb6);
    check.extend(present.to_be_bytes());
    check.extend([0x57, 0xb1]); // pop; return
    let mut init = Vec::new();
    for name in refused_methods {
        let s = pool.string(name);
        init.push(0x13);
        init.extend(s.to_be_bytes());
    }
    init.push(0xb8); // invokestatic Set.of
    init.extend(of.to_be_bytes());
    init.push(0x57);
    for class in refused_classes {
        let c = pool.class(class);
        init.push(0x13);
        init.extend(c.to_be_bytes());
    }
    init.push(0xb8);
    init.extend(of.to_be_bytes());
    init.extend([0x57, 0xb1]);
    let descriptor = pool.utf8("()V");
    let (expose_methods, clinit) = (pool.utf8("exposeMethods"), pool.utf8("<clinit>"));
    let check = code_attribute(&mut pool, &check);
    let init = code_attribute(&mut pool, &init);
    write_class(
        pool,
        PUBLIC,
        this,
        object,
        &[],
        &[],
        &[(PUBLIC, expose_methods, descriptor, vec![check]), (STATIC, clinit, descriptor, vec![init])],
    )
}

/// `zombie/Lua/LuaManager$GlobalObject`, a method for each of `globals` marked `@LuaMethod(name = ..., global = true)`.
pub fn global_object(globals: &[&str]) -> Vec<u8> {
    let mut pool = Pool::default();
    let this = pool.class("zombie/Lua/LuaManager$GlobalObject");
    let object = pool.class("java/lang/Object");
    let descriptor = pool.utf8("()V");
    let annotations = pool.utf8("RuntimeVisibleAnnotations");
    let kind = pool.utf8("Lse/krka/kahlua/integration/annotations/LuaMethod;");
    let (name_key, global_key) = (pool.utf8("name"), pool.utf8("global"));
    let yes = pool.integer(1);
    let mut methods = Vec::new();
    for global in globals {
        let java = pool.utf8(&format!("java_{global}"));
        let lua = pool.utf8(global);
        let mut bytes = vec![0, 1];
        bytes.extend(kind.to_be_bytes());
        bytes.extend(2u16.to_be_bytes());
        bytes.extend(name_key.to_be_bytes());
        bytes.push(b's');
        bytes.extend(lua.to_be_bytes());
        bytes.extend(global_key.to_be_bytes());
        bytes.push(b'Z');
        bytes.extend(yes.to_be_bytes());
        methods.push((PUBLIC | STATIC, java, descriptor, vec![(annotations, bytes)]));
    }
    write_class(pool, PUBLIC, this, object, &[], &[], &methods)
}

/// A class whose code `rawset`s each (name, value) pair into a table, both as string constants, and calls each of
/// `registrars`' static `register`, as `zombie/Lua/LuaManager` calls `LuaHookManager.register`.
pub fn rawsetter(name: &str, pairs: &[(&str, &str)], registrars: &[&str]) -> Vec<u8> {
    let mut pool = Pool::default();
    let this = pool.class(name);
    let object = pool.class("java/lang/Object");
    let rawset = pool.method("se/krka/kahlua/vm/KahluaTable", "rawset");
    let mut code = Vec::new();
    for (name, value) in pairs {
        let (n, v) = (pool.string(name), pool.string(value));
        code.push(0x2b); // aload_1
        code.push(0x13);
        code.extend(n.to_be_bytes());
        code.push(0x13);
        code.extend(v.to_be_bytes());
        code.push(0xb9); // invokeinterface rawset
        code.extend(rawset.to_be_bytes());
        code.extend([3, 0]);
    }
    for registrar in registrars {
        let call = pool.method(registrar, "register");
        code.push(0x2b);
        code.push(0xb8);
        code.extend(call.to_be_bytes());
    }
    code.push(0xb1);
    let (name, descriptor) = (pool.utf8("init"), pool.utf8("()V"));
    let attribute = code_attribute(&mut pool, &code);
    write_class(pool, PUBLIC, this, object, &[], &[], &[(PUBLIC | STATIC, name, descriptor, vec![attribute])])
}

/// A jar holding these class files, by name (`zombie/inventory/InventoryItem`).
pub fn jar(path: &Path, classes: &[(&str, Vec<u8>)]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in classes {
        zip.start_file(format!("{name}.class"), options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

/// A jimage (format 1.0, little-endian, nothing compressed) holding these class files, by module and name.
pub fn jimage(path: &Path, classes: &[(&str, &str, Vec<u8>)]) {
    let mut strings: Vec<u8> = Vec::new();
    let mut at: HashMap<String, u32> = HashMap::new();
    let mut string = |s: &str, strings: &mut Vec<u8>| -> u32 {
        *at.entry(s.to_string()).or_insert_with(|| {
            let offset = strings.len() as u32;
            strings.extend(s.as_bytes());
            strings.push(0);
            offset
        })
    };
    string("", &mut strings);
    let (mut locations, mut offsets, mut content) = (Vec::new(), Vec::new(), Vec::new());
    for (module, name, bytes) in classes {
        let (parent, base) = name.rsplit_once('/').unwrap_or(("", name));
        offsets.push(locations.len() as u32);
        let values = [
            (1u8, string(module, &mut strings)),
            (2, string(parent, &mut strings)),
            (3, string(base, &mut strings)),
            (4, string("class", &mut strings)),
            (5, content.len() as u32),
            (7, bytes.len() as u32),
        ];
        for (kind, value) in values {
            locations.push(kind << 3 | 3);
            locations.extend(value.to_be_bytes());
        }
        locations.push(0);
        content.extend(bytes);
    }
    let n = classes.len() as u32;
    let mut out = Vec::new();
    out.extend(0xCAFE_DADAu32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend((locations.len() as u32).to_le_bytes());
    out.extend((strings.len() as u32).to_le_bytes());
    for _ in 0..n {
        out.extend(0i32.to_le_bytes()); // redirect: not read
    }
    for o in offsets {
        out.extend(o.to_le_bytes());
    }
    out.extend(&locations);
    out.extend(&strings);
    out.extend(&content);
    std::fs::write(path, out).unwrap();
}

/// A fake install in `dir`. What each exposed class has, worked out by hand from the classes below and the rules
/// the fake exposers set (`setExposed`: Item, Food, Holder, List, Gadget, Secret, ItemKey and ItemKey$Food, and MapThing
/// through the helper; DebugOnly only under `Core.debug`, so not; Secret refused, but its `reveal` exposed by itself;
/// `wait` and `notify` refused on Object; `HIDDEN` hides a member). As in the game, only those are exposed: Drink and
/// Plain, which Item's methods name, are not, though an exposed class (Item) is above Drink.
///   - Item: getType, getWeight, asFood, asDrink, plain, access$000 (own, synthetic included), getName (Thing's), name
///     (Named's), Object's equals, hashCode, toString and notifyAll; static create and Thing's make; static fields
///     LIMIT and Thing's COUNT; a public constructor; instanceof answers only Item (Thing, Object and Named are not
///     exposed). Not: Thing's private secret or hidden hiddenOne, its hidden field or its instance field, Object's
///     protected finalize or refused wait and notify;
///   - Food (zombie/inventory): below Item: getHunger and all Item's methods, statics and fields; a public
///     constructor; instanceof answers Food and Item. Its simple name is ItemKey$Food's too, so ambiguous;
///   - ItemKey and ItemKey$Food (zombie/scripting): static fields NAME and APPLE, with Object's methods;
///   - Holder: holds; abstract, but its constructor is public, so `new` as Kahlua gives it; unchecked, as
///     `missing/Base` is in neither the jar nor the runtime;
///   - Gadget: an interface: spin, and none of Object's methods;
///   - List: the runtime's own: get and size, with Object's;
///   - MapThing: mark, with Object's;
///   - Secret: reveal alone.
///
/// The global functions are getPlayer and getSpecificPlayer, and the globals rawset are Events and actual (not
/// "value", which is what actual is set to) by LuaManager, and Hook by LuaHookManager, which LuaManager calls.
pub fn install(dir: &Path) {
    std::fs::create_dir_all(dir.join("jre64/lib")).unwrap();
    let object = Class {
        access: PUBLIC,
        name: "java/lang/Object",
        super_class: None,
        interfaces: vec![],
        fields: vec![],
        methods: vec![
            m(PUBLIC, "<init>"),
            m(PUBLIC, "equals"),
            m(PUBLIC, "hashCode"),
            m(PUBLIC, "toString"),
            m(PUBLIC | FINAL, "wait"),
            m(PUBLIC | FINAL, "notify"),
            m(PUBLIC | FINAL, "notifyAll"),
            m(PROTECTED, "finalize"),
        ],
    };
    let named = Class {
        access: PUBLIC | INTERFACE | ABSTRACT,
        name: "fake/Named",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC | ABSTRACT, "name")],
    };
    let list = Class {
        access: PUBLIC,
        name: "fake/List",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "size"), m(PUBLIC, "get")],
    };
    jimage(
        &dir.join("jre64/lib/modules"),
        &[
            ("java.base", "java/lang/Object", class_file(&object)),
            ("java.base", "fake/Named", class_file(&named)),
            ("java.base", "fake/List", class_file(&list)),
        ],
    );
    let thing = Class {
        access: PUBLIC,
        name: "zombie/Thing",
        super_class: Some("java/lang/Object"),
        interfaces: vec!["fake/Named"],
        fields: vec![m(PUBLIC | STATIC, "COUNT"), (PUBLIC | STATIC, "hiddenField", "I", true), m(PUBLIC, "mine")],
        methods: vec![
            m(PUBLIC, "<init>"),
            m(PUBLIC, "getName"),
            m(PUBLIC | STATIC, "make"),
            m(PRIVATE, "secret"),
            (PUBLIC, "hiddenOne", "()V", true),
        ],
    };
    let item = Class {
        access: PUBLIC,
        name: "zombie/inventory/Item",
        super_class: Some("zombie/Thing"),
        interfaces: vec![],
        fields: vec![m(PUBLIC | STATIC | FINAL, "LIMIT")],
        methods: vec![
            m(PUBLIC, "<init>"),
            m(PUBLIC, "getType"),
            m(PUBLIC, "getWeight"),
            (PUBLIC, "asFood", "()Lzombie/inventory/Food;", false),
            (PUBLIC, "asDrink", "()Lzombie/inventory/Drink;", false),
            (PUBLIC, "plain", "(Lzombie/Plain;)V", false),
            m(PUBLIC | STATIC, "create"),
            m(PUBLIC | SYNTHETIC, "access$000"),
        ],
    };
    let food = Class {
        access: PUBLIC,
        name: "zombie/inventory/Food",
        super_class: Some("zombie/inventory/Item"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "<init>"), m(PUBLIC, "getHunger")],
    };
    let drink = Class {
        access: PUBLIC,
        name: "zombie/inventory/Drink",
        super_class: Some("zombie/inventory/Item"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "getThirst")],
    };
    let plain = Class {
        access: PUBLIC,
        name: "zombie/Plain",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "plainThing")],
    };
    let holder = Class {
        access: PUBLIC | ABSTRACT,
        name: "zombie/Holder",
        super_class: Some("missing/Base"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "<init>"), m(PUBLIC, "holds")],
    };
    let gadget = Class {
        access: PUBLIC | INTERFACE | ABSTRACT,
        name: "zombie/Gadget",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC | ABSTRACT, "spin")],
    };
    let item_key = Class {
        access: PUBLIC,
        name: "zombie/scripting/ItemKey",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![m(PUBLIC | STATIC, "NAME")],
        methods: vec![],
    };
    let item_key_food = Class {
        access: PUBLIC,
        name: "zombie/scripting/ItemKey$Food",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![m(PUBLIC | STATIC | FINAL, "APPLE")],
        methods: vec![],
    };
    let debug_only = Class {
        access: PUBLIC,
        name: "zombie/DebugOnly",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "inspect")],
    };
    let map_thing = Class {
        access: PUBLIC,
        name: "zombie/MapThing",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "mark")],
    };
    let secret = Class {
        access: PUBLIC,
        name: "zombie/Secret",
        super_class: Some("java/lang/Object"),
        interfaces: vec![],
        fields: vec![],
        methods: vec![m(PUBLIC, "reveal"), m(PUBLIC, "other")],
    };
    let exposed = [
        "zombie/inventory/Item",
        "zombie/inventory/Food",
        "zombie/Holder",
        "fake/List",
        "zombie/Gadget",
        "zombie/Secret",
        "zombie/scripting/ItemKey",
        "zombie/scripting/ItemKey$Food",
    ];
    jar(
        &dir.join("projectzomboid.jar"),
        &[
            (
                "zombie/Lua/LuaManager$Exposer",
                exposer(&exposed, &["zombie/Helper"], &[("zombie/Secret", "reveal")], &["zombie/DebugOnly"]),
            ),
            ("zombie/Helper", helper("zombie/Helper", &["zombie/MapThing"])),
            (
                "se/krka/kahlua/integration/expose/LuaJavaClassExposer",
                lua_exposer(&["wait", "notify"], &["zombie/Secret"]),
            ),
            ("zombie/Lua/LuaManager$GlobalObject", global_object(&["getPlayer", "getSpecificPlayer"])),
            (
                "zombie/Lua/LuaManager",
                rawsetter(
                    "zombie/Lua/LuaManager",
                    &[("Events", "events"), ("actual", "value")],
                    &["zombie/Lua/LuaHookManager"],
                ),
            ),
            ("zombie/Lua/LuaHookManager", rawsetter("zombie/Lua/LuaHookManager", &[("Hook", "hook")], &[])),
            ("zombie/scripting/ItemKey", class_file(&item_key)),
            ("zombie/scripting/ItemKey$Food", class_file(&item_key_food)),
            ("zombie/DebugOnly", class_file(&debug_only)),
            ("zombie/Thing", class_file(&thing)),
            ("zombie/inventory/Item", class_file(&item)),
            ("zombie/inventory/Food", class_file(&food)),
            ("zombie/inventory/Drink", class_file(&drink)),
            ("zombie/Plain", class_file(&plain)),
            ("zombie/Holder", class_file(&holder)),
            ("zombie/Gadget", class_file(&gadget)),
            ("zombie/MapThing", class_file(&map_thing)),
            ("zombie/Secret", class_file(&secret)),
        ],
    );
}
