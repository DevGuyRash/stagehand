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
        self.method_typed(owner, name, "()V")
    }
    fn field_typed(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        let owner = self.class(owner);
        let nat = self.name_and_type(name, descriptor);
        let mut bytes = vec![9];
        bytes.extend(owner.to_be_bytes());
        bytes.extend(nat.to_be_bytes());
        self.add(&bytes)
    }
    fn method_typed(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        let owner = self.class(owner);
        let nat = self.name_and_type(name, descriptor);
        let mut bytes = vec![10];
        bytes.extend(owner.to_be_bytes());
        bytes.extend(nat.to_be_bytes());
        self.add(&bytes)
    }
    fn name_and_type(&mut self, name: &str, descriptor: &str) -> u16 {
        let (name, descriptor) = (self.utf8(name), self.utf8(descriptor));
        let mut bytes = vec![12];
        bytes.extend(name.to_be_bytes());
        bytes.extend(descriptor.to_be_bytes());
        self.add(&bytes)
    }
    fn float(&mut self, v: f32) -> u16 {
        let mut bytes = vec![4];
        bytes.extend(v.to_bits().to_be_bytes());
        self.add(&bytes)
    }
    /// A double, which takes two slots of the pool.
    fn double(&mut self, v: f64) -> u16 {
        let mut bytes = vec![6];
        bytes.extend(v.to_bits().to_be_bytes());
        let i = self.add(&bytes);
        self.count += 1;
        i
    }
    fn method_handle(&mut self, kind: u8, reference: u16) -> u16 {
        let mut bytes = vec![15, kind];
        bytes.extend(reference.to_be_bytes());
        self.add(&bytes)
    }
    fn method_type(&mut self, descriptor: &str) -> u16 {
        let descriptor = self.utf8(descriptor);
        let mut bytes = vec![16];
        bytes.extend(descriptor.to_be_bytes());
        self.add(&bytes)
    }
    /// A call site: its entry in the class's bootstrap table, and its name and type.
    fn invoke_dynamic(&mut self, bootstrap: u16, name: &str, descriptor: &str) -> u16 {
        let nat = self.name_and_type(name, descriptor);
        let mut bytes = vec![18];
        bytes.extend(bootstrap.to_be_bytes());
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
    code_with(pool, code, &[])
}

/// A `Code` attribute with exception handlers (start, end, handler, caught class or 0 for any).
fn code_with(pool: &mut Pool, code: &[u8], handlers: &[[u16; 4]]) -> (u16, Vec<u8>) {
    let name = pool.utf8("Code");
    let mut bytes = vec![0, 4, 0, 1];
    bytes.extend((code.len() as u32).to_be_bytes());
    bytes.extend(code);
    bytes.extend((handlers.len() as u16).to_be_bytes());
    for handler in handlers {
        for v in handler {
            bytes.extend(v.to_be_bytes());
        }
    }
    bytes.extend([0, 0]);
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
    write_class_with(pool, access, this, super_class, interfaces, fields, methods, &[])
}

#[allow(clippy::too_many_arguments)]
fn write_class_with(
    pool: Pool,
    access: u16,
    this: u16,
    super_class: u16,
    interfaces: &[u16],
    fields: &[Member],
    methods: &[Member],
    class_attributes: &[(u16, Vec<u8>)],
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
    out.extend((class_attributes.len() as u16).to_be_bytes());
    for (attribute, bytes) in class_attributes {
        out.extend(attribute.to_be_bytes());
        out.extend((bytes.len() as u32).to_be_bytes());
        out.extend(bytes);
    }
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

/// `zombie/Rules`, the class the facts tests read, in builds of one source and of single changes to it:
/// - 0: as written here;
/// - 1: the same code rebuilt: another layout of the constant pool (so `formula` loads 1.5 with `ldc_w`, not `ldc`),
///   a line-number table in every method, and an unused entry first in the bootstrap table;
/// - 2: `formula`'s 40 is 41;
/// - 3: the lambda's body multiplies by 3, not 2;
/// - 4: the string concatenation's recipe is `new=\1`, not `old=\1`;
/// - 5: `dispatch`'s lookupswitch key is 8, not 7;
/// - 6: `dispatch`'s first handler catches `java/lang/Exception`, not `java/lang/RuntimeException`;
/// - 7: `steady` is synchronized;
/// - 8: `steady` calls `getName`, not `getType`;
/// - 9: the lambda is named `lambda$named$1`, as when another lambda comes before it, behind an unused bootstrap entry;
/// - 10: the enum switch's table (`rules_map_class`) maps `Kind.SPRINT`, not `Kind.RUN`;
/// - 11: that table's class is `zombie/Rules$2`, not `zombie/Rules$1`, as when an anonymous class comes before it.
pub fn rules_class(build: u8) -> Vec<u8> {
    let mut pool = Pool::default();
    if build == 1 {
        // Another layout: names and constants that come first in this build.
        pool.utf8("LineNumberTable");
        pool.long(7);
        pool.utf8("zz-unused");
    }
    let this = pool.class("zombie/Rules");
    let object = pool.class("java/lang/Object");
    let constant_value = pool.utf8("ConstantValue");
    let reach = pool.float(0.72);
    let count = pool.integer(3);
    let big = pool.long(5_000_000_000);
    let ratio = pool.double(0.25);
    let label = pool.string("bite");
    let on = pool.integer(1);
    let quote = pool.string("a\"b\\\tc\u{1}d");
    let neg_zero = pool.double(-0.0);
    let huge = pool.long((1 << 53) + 1);
    let one_and_a_half = pool.float(1.5);
    assert!(one_and_a_half < 256, "within reach of ldc");
    let get_type = pool.method("zombie/inventory/Item", if build == 8 { "getName" } else { "getType" });
    let (f_desc, d_desc, j_desc, i_desc, z_desc, s_desc) = (
        pool.utf8("F"),
        pool.utf8("D"),
        pool.utf8("J"),
        pool.utf8("I"),
        pool.utf8("Z"),
        pool.utf8("Ljava/lang/String;"),
    );
    let field = |pool: &mut Pool, name: &str, descriptor: u16, value: Option<u16>| -> Member {
        let attributes = value.map(|v| vec![(constant_value, v.to_be_bytes().to_vec())]).unwrap_or_default();
        (PUBLIC | STATIC | FINAL, pool.utf8(name), descriptor, attributes)
    };
    let fields = vec![
        field(&mut pool, "REACH", f_desc, Some(reach)),
        field(&mut pool, "COUNT", i_desc, Some(count)),
        field(&mut pool, "BIG", j_desc, Some(big)),
        field(&mut pool, "RATIO", d_desc, Some(ratio)),
        field(&mut pool, "LABEL", s_desc, Some(label)),
        field(&mut pool, "SET", i_desc, None),
        field(&mut pool, "ON", z_desc, Some(on)),
        field(&mut pool, "QUOTE", s_desc, Some(quote)),
        field(&mut pool, "NEG_ZERO", d_desc, Some(neg_zero)),
        field(&mut pool, "HUGE", j_desc, Some(huge)),
    ];
    let lines = pool.utf8("LineNumberTable");
    let method_code = |pool: &mut Pool, code: &[u8], handlers: &[[u16; 4]]| -> (u16, Vec<u8>) {
        let (name, mut bytes) = code_with(pool, code, handlers);
        if build == 1 {
            // A line-number table: one entry, line 10 at pc 0.
            bytes.truncate(bytes.len() - 2);
            bytes.extend(1u16.to_be_bytes());
            bytes.extend(lines.to_be_bytes());
            bytes.extend(6u32.to_be_bytes());
            bytes.extend([0, 1, 0, 0, 0, 10]);
        }
        (name, bytes)
    };

    // formula()V: iconst_2; bipush 40; ldc 1.5f; sipush 1000; return. formula(I)V: iconst_m1; pop; return.
    let forty = if build == 2 { 41 } else { 40 };
    let mut formula = vec![0x05, 0x10, forty];
    if build == 1 {
        formula.push(0x13);
        formula.extend(one_and_a_half.to_be_bytes());
    } else {
        formula.extend([0x12, one_and_a_half as u8]);
    }
    formula.extend([0x11, 0x03, 0xe8, 0xb1]);

    // steady()V: aload_0; invokevirtual Item.getType; ifeq +4 (to the second return); return; return.
    let mut steady = vec![0x2a, 0xb6];
    steady.extend(get_type.to_be_bytes());
    steady.extend([0x99, 0x00, 0x04, 0xb1, 0xb1]);

    // dispatch(I)V, by pc:
    //  0 iload_0; 1 tableswitch (padded to 4) default +23, 0..1, +23, +59; 24 iload_0; 25 lookupswitch (padded to 28)
    //  default +19, one pair 7: +35; 44 wide iinc 0 300; 50 goto_w +5; 55 nop; 56 iload_0; 57 ifne -2 (back to 55);
    //  60 return; 61 pop; 62 return. Code from 55 to 60 is handled at 61, for a RuntimeException and then for any.
    let key = if build == 5 { 8 } else { 7 };
    let mut dispatch = vec![0x1a, 0xaa, 0, 0];
    for v in [23i32, 0, 1, 23, 59] {
        dispatch.extend(v.to_be_bytes());
    }
    dispatch.extend([0x1a, 0xab, 0, 0]);
    for v in [19i32, 1, key, 35] {
        dispatch.extend(v.to_be_bytes());
    }
    dispatch.extend([0xc4, 0x84, 0, 0, 0x01, 0x2c, 0xc8, 0, 0, 0, 5, 0x00, 0x1a, 0x9a, 0xff, 0xfe, 0xb1, 0x57, 0xb1]);
    let caught = pool.class(if build == 6 { "java/lang/Exception" } else { "java/lang/RuntimeException" });

    // named()V: invokedynamic (a lambda); pop; bipush 5; invokedynamic (a string concatenation); pop; return. The
    // lambda's body, a synthetic method of the class: iload_0; iconst_2; imul; ireturn.
    let lambda_name = if build == 9 { "lambda$named$1" } else { "lambda$named$0" };
    let metafactory = pool.method_typed("java/lang/invoke/LambdaMetafactory", "metafactory", "()V");
    let metafactory = pool.method_handle(6, metafactory);
    let int_int = pool.method_type("(I)I");
    let lambda = pool.method_typed("zombie/Rules", lambda_name, "(I)I");
    let lambda = pool.method_handle(6, lambda);
    let concat = pool.method_typed("java/lang/invoke/StringConcatFactory", "makeConcatWithConstants", "()V");
    let concat = pool.method_handle(6, concat);
    let recipe = pool.string(if build == 4 { "new=\u{1}" } else { "old=\u{1}" });
    let mut bootstrap: Vec<(u16, Vec<u16>)> = Vec::new();
    if build == 1 || build == 9 {
        bootstrap.push((concat, vec![recipe]));
    }
    let first = bootstrap.len() as u16;
    bootstrap.push((metafactory, vec![int_int, lambda, int_int]));
    bootstrap.push((concat, vec![recipe]));
    let make_lambda = pool.invoke_dynamic(first, "applyAsInt", "()Ljava/util/function/IntUnaryOperator;");
    let make_text = pool.invoke_dynamic(first + 1, "makeConcatWithConstants", "(I)Ljava/lang/String;");
    let mut named = vec![0xba];
    named.extend(make_lambda.to_be_bytes());
    named.extend([0, 0, 0x57, 0x10, 5, 0xba]);
    named.extend(make_text.to_be_bytes());
    named.extend([0, 0, 0x57, 0xb1]);
    let lambda_body = [0x1a, if build == 3 { 0x06 } else { 0x05 }, 0x68, 0xac];

    // choose(Lzombie/Kind;)V: getstatic the switch table; aload_0; invokevirtual Kind.ordinal; iaload; pop; return.
    let table = pool.field_typed(rules_map_name(build), "$SwitchMap$zombie$Kind", "[I");
    let ordinal = pool.method_typed("zombie/Kind", "ordinal", "()I");
    let mut choose = vec![0xb2];
    choose.extend(table.to_be_bytes());
    choose.extend([0x2a, 0xb6]);
    choose.extend(ordinal.to_be_bytes());
    choose.extend([0x2e, 0x57, 0xb1]);

    let (void, int_void) = (pool.utf8("()V"), pool.utf8("(I)V"));
    let steady_access = if build == 7 { PUBLIC | 0x0020 } else { PUBLIC };
    let methods = vec![
        (PUBLIC | STATIC, pool.utf8("formula"), void, vec![method_code(&mut pool, &formula, &[])]),
        (PUBLIC | STATIC, pool.utf8("formula"), int_void, vec![method_code(&mut pool, &[0x02, 0x57, 0xb1], &[])]),
        (steady_access, pool.utf8("steady"), void, vec![method_code(&mut pool, &steady, &[])]),
        (
            PUBLIC | STATIC,
            pool.utf8("dispatch"),
            int_void,
            vec![method_code(&mut pool, &dispatch, &[[55, 60, 61, caught], [55, 60, 61, 0]])],
        ),
        (PUBLIC | STATIC, pool.utf8("named"), void, vec![method_code(&mut pool, &named, &[])]),
        (
            PUBLIC | STATIC,
            pool.utf8("choose"),
            pool.utf8("(Lzombie/Kind;)V"),
            vec![method_code(&mut pool, &choose, &[])],
        ),
        (
            PRIVATE | STATIC | SYNTHETIC,
            pool.utf8(lambda_name),
            pool.utf8("(I)I"),
            vec![method_code(&mut pool, &lambda_body, &[])],
        ),
    ];
    let mut table = (bootstrap.len() as u16).to_be_bytes().to_vec();
    for (handle, args) in &bootstrap {
        table.extend(handle.to_be_bytes());
        table.extend((args.len() as u16).to_be_bytes());
        for a in args {
            table.extend(a.to_be_bytes());
        }
    }
    let attributes = [(pool.utf8("BootstrapMethods"), table)];
    write_class_with(pool, PUBLIC, this, object, &[], &fields, &methods, &attributes)
}

/// The name of the class holding `zombie/Rules`' enum switch table in `build`.
pub fn rules_map_name(build: u8) -> &'static str {
    if build == 11 { "zombie/Rules$2" } else { "zombie/Rules$1" }
}

/// The class javac makes for `zombie/Rules`' switch on `zombie/Kind`: a synthetic `$SwitchMap$zombie$Kind` and a static
/// initializer that fills it: invokestatic Kind.values; arraylength; newarray int; putstatic the table; getstatic the
/// table; getstatic Kind.RUN (SPRINT in build 10); invokevirtual Kind.ordinal; iconst_1; iastore; return.
pub fn rules_map_class(build: u8) -> Vec<u8> {
    let mut pool = Pool::default();
    let name = rules_map_name(build);
    let this = pool.class(name);
    let object = pool.class("java/lang/Object");
    let values = pool.method_typed("zombie/Kind", "values", "()[Lzombie/Kind;");
    let table = pool.field_typed(name, "$SwitchMap$zombie$Kind", "[I");
    let kind = pool.field_typed("zombie/Kind", if build == 10 { "SPRINT" } else { "RUN" }, "Lzombie/Kind;");
    let ordinal = pool.method_typed("zombie/Kind", "ordinal", "()I");
    let mut code = vec![0xb8];
    code.extend(values.to_be_bytes());
    code.extend([0xbe, 0xbc, 10, 0xb3]);
    code.extend(table.to_be_bytes());
    code.push(0xb2);
    code.extend(table.to_be_bytes());
    code.push(0xb2);
    code.extend(kind.to_be_bytes());
    code.push(0xb6);
    code.extend(ordinal.to_be_bytes());
    code.extend([0x04, 0x4f, 0xb1]);
    let fields = vec![(STATIC | FINAL | SYNTHETIC, pool.utf8("$SwitchMap$zombie$Kind"), pool.utf8("[I"), Vec::new())];
    let clinit = (STATIC, pool.utf8("<clinit>"), pool.utf8("()V"), vec![code_attribute(&mut pool, &code)]);
    write_class(pool, SYNTHETIC, this, object, &[], &fields, &[clinit])
}

pub fn rules_install(dir: &Path, build: u8) {
    std::fs::create_dir_all(dir).unwrap();
    jar(
        &dir.join("projectzomboid.jar"),
        &[("zombie/Rules", rules_class(build)), (rules_map_name(build), rules_map_class(build))],
    );
}

/// A runtime-visible JAXB annotation carrying its XML element name.
fn xml_annotation(pool: &mut Pool, annotation: &str, tag: &str) -> (u16, Vec<u8>) {
    let mut bytes = 1u16.to_be_bytes().to_vec();
    bytes.extend(pool.utf8(&format!("Ljavax/xml/bind/annotation/{annotation};")).to_be_bytes());
    bytes.extend(1u16.to_be_bytes());
    bytes.extend(pool.utf8("name").to_be_bytes());
    bytes.push(b's');
    bytes.extend(pool.utf8(tag).to_be_bytes());
    (pool.utf8("RuntimeVisibleAnnotations"), bytes)
}

/// A bucket whose load hook reads a field on itself, so a javac renumbering changes
/// both its class name and a symbolic reference in its unchanged method body.
fn anonymous_bucket(name: &str, superclass: &str) -> Vec<u8> {
    let mut pool = Pool::default();
    let this = pool.class(name);
    let parent = pool.class(superclass);
    let mut init = vec![0x2a, 0xb7];
    init.extend(pool.method(superclass, "<init>").to_be_bytes());
    init.push(0xb1);
    let mut hook = vec![0x2a, 0xb4];
    hook.extend(pool.field_typed(name, "active", "Z").to_be_bytes());
    hook.extend([0x57, 0xb1]);
    let fields = [(PRIVATE, pool.utf8("active"), pool.utf8("Z"), vec![])];
    let methods = [
        (PUBLIC, pool.utf8("<init>"), pool.utf8("()V"), vec![code_attribute(&mut pool, &init)]),
        (PUBLIC, pool.utf8("OnLoadedAfterLua"), pool.utf8("()V"), vec![code_attribute(&mut pool, &hook)]),
    ];
    write_class(pool, PUBLIC, this, parent, &[], &fields, &methods)
}

/// The CLI's fake install includes the methods involved in reading vanilla files. An optional
/// method gets an extra nop to simulate an engine update with the same game data.
pub fn facts_install(dir: &Path, build: u8, changed: Option<(&str, &str)>) {
    let readers: &[(&str, &[&str])] = &[
        ("zombie/FileGuidTable", &["<init>", "getFilePathFromGuid", "loaded", "setModID"]),
        (
            "zombie/ZomboidFileSystem",
            &[
                "getFilePathFromGuid",
                "getRelativeFile",
                "init",
                "isValidFilePathGuid",
                "loadFileGuidTable",
                "resolveFileOrGUID",
                "resolveRelativePath",
                "searchFolders",
            ],
        ),
        ("zombie/Lua/KahluaNumberConverter", &["install"]),
        ("zombie/Lua/KahluaNumberConverter$NumberToLuaConverter", &["fromJavaToLua"]),
        ("zombie/core/BoxedStaticValues", &["toDouble", "<clinit>"]),
        ("zombie/core/IndieFileLoader", &["getStreamReader"]),
        ("zombie/core/LanguageFile", &["<init>"]),
        ("zombie/core/Languages", &["getByName", "init", "loadLanguageDirectory", "loadTranslateDirectory"]),
        (
            "zombie/core/Translator",
            &[
                "<clinit>",
                "forLanguageStack",
                "formatFixer",
                "getTextInternal",
                "loadFiles",
                "tryFillMapFromFile",
                "getText",
                "reportMissingArgumentsFromPastAbuse",
                "fixupArgs",
                "getDisplayItemName",
                "getItemNameFromFullType",
                "getItemEvolvedRecipeName",
                "setDefaultItemEvolvedRecipeName",
                "getRecipeName",
                "getRecipeGroupName",
                "getMoveableDisplayName",
            ],
        ),
        ("zombie/core/Translator$1", &["<init>"]),
        ("zombie/scripting/ScriptBucket", &["<init>", "CreateFromTokenPP", "LoadScripts"]),
        (
            "zombie/scripting/ScriptManager",
            &[
                "<init>",
                "loadScripts",
                "LoadedAfterLua",
                "PostTileDefinitions",
                "PostWorldDictionaryInit",
                "CreateFromToken",
                "Load",
                "LoadFile",
                "ParseScript",
                "searchFolders",
            ],
        ),
        (
            "zombie/scripting/ScriptBucketCollection",
            &[
                "<init>",
                "LoadScripts",
                "PreReloadScripts",
                "PostLoadScripts",
                "getAllScripts",
                "OnScriptsLoaded",
                "OnLoadedAfterLua",
                "OnPostTileDefinitions",
                "OnPostWorldDictionaryInit",
            ],
        ),
        ("zombie/scripting/ScriptParser$Value", &["getKey", "getValue"]),
        ("zombie/core/math/PZMath", &["max"]),
        ("zombie/inventory/ItemTags", &["Init"]),
        ("zombie/scripting/objects/ItemTag", &["get"]),
        ("zombie/scripting/objects/ItemBodyLocation", &["get"]),
        ("zombie/scripting/objects/WeaponCategory", &["get"]),
        ("zombie/scripting/objects/AmmoType", &["get"]),
        ("zombie/scripting/objects/BookSubject", &["get"]),
        ("zombie/scripting/objects/MagazineSubject", &["get"]),
        ("zombie/scripting/entity/ComponentScript", &["<init>"]),
        ("zombie/scripting/ScriptParser", &["parse", "parseTokens", "readBlock", "stripComments"]),
        (
            "zombie/scripting/entity/GameEntityScript",
            &[
                "LoadComponentBlock",
                "LoadAttribute",
                "OnScriptsLoaded",
                "OnLoadedAfterLua",
                "OnPostWorldDictionaryInit",
                "PreReload",
            ],
        ),
        ("zombie/entity/components/attributes/Attribute", &["<clinit>", "TypeFromName", "registerType"]),
        (
            "zombie/scripting/objects/BaseScriptObject",
            &[
                "LoadCommonBlock",
                "OnScriptsLoaded",
                "OnLoadedAfterLua",
                "OnPostWorldDictionaryInit",
                "PreReload",
                "InitLoadPP",
                "reset",
            ],
        ),
        ("zombie/scripting/objects/ResourceLocation", &["of", "<init>"]),
        ("zombie/scripting/objects/Registry", &["get"]),
        ("zombie/scripting/entity/components/attributes/AttributesScript", &["parseKeyValue"]),
        ("zombie/scripting/ScriptType", &["<clinit>", "getScriptTag"]),
        ("zombie/entity/ComponentType", &["<clinit>"]),
        (
            "zombie/scripting/entity/components/fluids/FluidContainerScript",
            &["load", "OnScriptsLoaded", "loadBlockFluids", "readFluid", "getOrCreateFluidScript"],
        ),
        ("zombie/scripting/objects/EvolvedRecipe", &["Load"]),
        (
            "zombie/scripting/objects/Item",
            &[
                "DoParam",
                "Load",
                "OnScriptsLoaded",
                "InstanceItem",
                "resolveModelScripts",
                "resolveItemTypes",
                "DoParam_VehiclePartModel",
                "addResearchableRecipe",
            ],
        ),
        ("zombie/scripting/objects/ModelScript", &["ScriptsLoaded"]),
        ("zombie/scripting/objects/ModelKey", &["<init>"]),
        ("zombie/scripting/entity/components/contextmenuconfig/ContextMenuConfigScript", &["load", "LoadEntry"]),
        ("zombie/entity/components/combat/DurabilityScript", &["load"]),
        ("zombie/iso/enums/MaterialType", &["<clinit>"]),
        ("zombie/scripting/objects/ItemType", &["<clinit>", "get"]),
        ("zombie/characterTextures/BloodClothingType", &["fromString"]),
        ("zombie/entity/components/fluids/FluidUtil", &["getMinContainerCapacity"]),
        (
            "zombie/scripting/objects/ScriptModule",
            &["<init>", "CreateFromTokenPP", "GetTokenType", "Load", "ParseScriptPP"],
        ),
        (
            "zombie/util/PZXmlUtil",
            &[
                "<clinit>",
                "createNewDocument",
                "includeAnotherFile",
                "isTextOnly",
                "parseXml",
                "parseXmlInternal",
                "parse",
                "resolve",
            ],
        ),
        ("zombie/core/skinnedmodel/advancedanimation/AdvancedAnimator", &["LoadDefaults"]),
        ("zombie/core/skinnedmodel/advancedanimation/AnimNode", &["Parse", "<init>", "<clinit>"]),
        ("zombie/core/skinnedmodel/advancedanimation/AnimEvent", &["<init>"]),
        ("zombie/core/skinnedmodel/advancedanimation/AnimEventSetVariable", &["<init>"]),
        ("zombie/core/skinnedmodel/advancedanimation/AnimEventFlagWhileAlive", &["<init>"]),
        (
            "zombie/core/skinnedmodel/advancedanimation/AnimCondition",
            &["parse", "<init>", "parseValue", "isTypeString"],
        ),
        ("zombie/core/skinnedmodel/advancedanimation/Anim2DBlendPicker", &["SetPickTriangles", "BuildHull"]),
        ("zombie/core/skinnedmodel/advancedanimation/Anim2DBlendPicker$Edge", &["<init>"]),
        ("zombie/core/skinnedmodel/advancedanimation/Anim2DBlendPicker$HullComparer", &["compare"]),
        ("zombie/core/skinnedmodel/advancedanimation/AnimationVariableReference", &["fromRawVariableName", "parse"]),
        ("zombie/util/list/PZArrayUtil", &["forEachReplace"]),
        ("zombie/util/PZXmlUtil$NamedTagEntry", &["getUniqueKey"]),
        ("zombie/util/PZXmlUtil$NamedTags", &["read"]),
        ("zombie/util/PZXmlUtil$TagTable", &["read"]),
        (
            "zombie/util/StringUtils",
            &[
                "isNullOrEmpty",
                "isNullOrWhitespace",
                "isWhitespace",
                "discardNullOrWhitespace",
                "tryParseFloat",
                "tryParseBoolean",
                "isValidVariableName",
            ],
        ),
    ];
    let mut classes = vec![("zombie/Rules", rules_class(build)), (rules_map_name(build), rules_map_class(build))];
    for &(name, methods) in readers {
        let mut pool = Pool::default();
        let this = pool.class(name);
        let superclass = match name {
            "zombie/scripting/objects/Item" => "zombie/scripting/entity/GameEntityScript",
            "zombie/scripting/entity/GameEntityScript"
            | "zombie/scripting/objects/EvolvedRecipe"
            | "zombie/scripting/entity/ComponentScript" => "zombie/scripting/objects/BaseScriptObject",
            "zombie/scripting/entity/components/attributes/AttributesScript"
            | "zombie/scripting/entity/components/contextmenuconfig/ContextMenuConfigScript"
            | "zombie/entity/components/combat/DurabilityScript"
            | "zombie/scripting/entity/components/fluids/FluidContainerScript" => {
                "zombie/scripting/entity/ComponentScript"
            }
            _ => "java/lang/Object",
        };
        let object = pool.class(superclass);
        let mut members = Vec::new();
        let mut fields = Vec::new();
        for &method in methods {
            let mut code = Vec::new();
            if changed == Some((name, method)) {
                code.push(0x00);
            }
            if method == "<init>" {
                code.extend([0x2a, 0xb7]);
                code.extend(pool.method(superclass, "<init>").to_be_bytes());
                if matches!(name, "zombie/scripting/ScriptManager" | "zombie/scripting/objects/ScriptModule") {
                    let (register, bucket) = if name == "zombie/scripting/ScriptManager" {
                        ("addBucketCollection", "zombie/scripting/ScriptBucketCollection")
                    } else {
                        ("addBucket", "zombie/scripting/ScriptBucket")
                    };
                    let ty = format!("L{bucket};");
                    let descriptor = pool.utf8(&format!("({ty}){ty}"));
                    let mut attr = code_attribute(&mut pool, &[0x2b, 0xb0]);
                    attr.1[2..4].copy_from_slice(&2u16.to_be_bytes());
                    members.push((PUBLIC, pool.utf8(register), descriptor, vec![attr]));
                    for field in ["items", "evolvedRecipes"] {
                        let concrete = if field == "items" && name == "zombie/scripting/ScriptManager" {
                            let bucket_name = if changed == Some((name, "renumber")) {
                                "zombie/scripting/ScriptManager$2"
                            } else {
                                "zombie/scripting/ScriptManager$1"
                            };
                            classes.push((bucket_name, anonymous_bucket(bucket_name, bucket)));
                            bucket_name
                        } else {
                            bucket
                        };
                        code.extend([0x2a, 0x2a, 0xbb]);
                        code.extend(pool.class(concrete).to_be_bytes());
                        code.extend([0x59, 0xb7]);
                        code.extend(pool.method(concrete, "<init>").to_be_bytes());
                        code.push(0xb6);
                        code.extend(pool.method_typed(name, register, &format!("({ty}){ty}")).to_be_bytes());
                        code.push(0xb5);
                        code.extend(pool.field_typed(name, field, &ty).to_be_bytes());
                        fields.push((PUBLIC, pool.utf8(field), pool.utf8(&ty), vec![]));
                    }
                }
            }
            let descriptor = if name == "zombie/entity/components/fluids/FluidUtil"
                && method == "getMinContainerCapacity"
            {
                code.push(0x13);
                code.extend(pool.float(0.05f32).to_be_bytes());
                "()F"
            } else if name == "zombie/scripting/objects/Item" && method == "DoParam" {
                let equals = pool.method_typed("java/lang/String", "equalsIgnoreCase", "(Ljava/lang/String;)Z");
                for (key, field, ty) in [
                    ("MaxDamage", "maxDamage", "F"),
                    ("SwingSound", "swingSound", "Ljava/lang/String;"),
                    ("SwingAnim", "swingAnim", "Ljava/lang/String;"),
                    ("SwingAnim", "unreachableFloat", "F"),
                    ("Weight", "actualWeight", "F"),
                    ("StaticModel", "staticModel", "Ljava/lang/String;"),
                    ("MagazineType", "magazineType", "Ljava/lang/String;"),
                    ("AimingMod", "aimingMod", "F"),
                ] {
                    code.extend([0x2b, 0x13]);
                    code.extend(pool.string(key).to_be_bytes());
                    code.push(0xb6);
                    code.extend(equals.to_be_bytes());
                    let branch = code.len();
                    code.extend([0x99, 0, 0, 0x2a, 0x2c]);
                    if ty == "F" {
                        code.push(0xb8);
                        code.extend(
                            pool.method_typed("java/lang/Float", "parseFloat", "(Ljava/lang/String;)F").to_be_bytes(),
                        );
                    }
                    code.push(0xb5);
                    let member = pool.field_typed(name, field, ty);
                    code.extend(member.to_be_bytes());
                    if key == "Weight" {
                        code.extend([0x2a, 0xb4]);
                        code.extend(member.to_be_bytes());
                        code.extend([0x0b, 0x96, 0x9c, 0, 8, 0x2a, 0x0b, 0xb5]);
                        code.extend(member.to_be_bytes());
                    }
                    fields.push((PUBLIC, pool.utf8(field), pool.utf8(ty), vec![]));
                    code.push(0xb1);
                    let end = (code.len() - branch) as i16;
                    code[branch + 1..branch + 3].copy_from_slice(&end.to_be_bytes());
                }
                "(Ljava/lang/String;Ljava/lang/String;)V"
            } else {
                if name == "zombie/scripting/objects/Item" {
                    let write = match method {
                        "resolveModelScripts" => Some(("staticModel", "Ljava/lang/String;", 0x01)),
                        "resolveItemTypes" => Some(("magazineType", "Ljava/lang/String;", 0x01)),
                        "InstanceItem" => Some(("aimingMod", "F", 0x0b)),
                        _ => None,
                    };
                    if let Some((field, ty, value)) = write {
                        code.extend([0x2a, value, 0xb5]);
                        code.extend(pool.field_typed(name, field, ty).to_be_bytes());
                    }
                }
                "()V"
            };
            code.push(if descriptor == "()F" { 0xae } else { 0xb1 });
            let access = if method == "<clinit>" || descriptor == "()F" { STATIC } else { PUBLIC };
            let mut attribute = code_attribute(&mut pool, &code);
            if descriptor != "()V" {
                attribute.1[2..4].copy_from_slice(&3u16.to_be_bytes());
            }
            members.push((access, pool.utf8(method), pool.utf8(descriptor), vec![attribute]));
        }
        if name == "zombie/scripting/objects/Item" {
            let mut setter = vec![0x2a, 0x01, 0xb5];
            setter.extend(pool.field_typed(name, "swingSound", "Ljava/lang/String;").to_be_bytes());
            setter.push(0xb1);
            members.push((PUBLIC, pool.utf8("setSilent"), pool.utf8("()V"), vec![code_attribute(&mut pool, &setter)]));
            if changed == Some((name, "OnLoadedAfterLua")) {
                let mut hook = vec![0x2a, 0xb6];
                hook.extend(pool.method(name, "setSilent").to_be_bytes());
                hook.push(0xb1);
                members.push((
                    PUBLIC,
                    pool.utf8("OnLoadedAfterLua"),
                    pool.utf8("()V"),
                    vec![code_attribute(&mut pool, &hook)],
                ));
            }
        }
        let mut annotations = Vec::new();
        let string = "Ljava/lang/String;";
        let bound: &[(&str, &str, &str)] = match name {
            "zombie/core/skinnedmodel/advancedanimation/AnimNode" => {
                annotations.push(xml_annotation(&mut pool, "XmlRootElement", "animNode"));
                &[
                    ("name", string, "m_Name"),
                    ("speedScale", if changed == Some((name, "<xml-binding>")) { "F" } else { string }, "m_SpeedScale"),
                    ("events", "Ljava/util/List;", "m_Events"),
                ]
            }
            "zombie/core/skinnedmodel/advancedanimation/AnimEvent" => &[
                ("eventName", string, "m_EventName"),
                ("parameterValue", string, "m_ParameterValue"),
                ("timePc", "F", "m_TimePc"),
            ],
            _ => &[],
        };
        for &(field, descriptor, tag) in bound {
            let mut attributes = vec![xml_annotation(&mut pool, "XmlElement", tag)];
            if field == "events" {
                let list = pool.utf8("Ljava/util/List<Lzombie/core/skinnedmodel/advancedanimation/AnimEvent;>;");
                attributes.push((pool.utf8("Signature"), list.to_be_bytes().to_vec()));
            }
            fields.push((PUBLIC, pool.utf8(field), pool.utf8(descriptor), attributes));
        }
        classes.push((name, write_class_with(pool, PUBLIC, this, object, &[], &fields, &members, &annotations)));
    }
    std::fs::create_dir_all(dir).unwrap();
    jar(&dir.join("projectzomboid.jar"), &classes);
}
