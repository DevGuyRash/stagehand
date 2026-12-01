//! The game doubles a unit test can require as `stagehand/doubles`: the Lua library in `doubles.lua` over the game's
//! API (`crate::game_api`), which the natives here answer from.

use crate::game_api::Api;
use kahlua::{Ctx, Lua, Ret, Value};
use std::sync::Arc;

const DOUBLES: &str = include_str!("doubles.lua");

/// Make `require "stagehand/doubles"` give the library over `api`, or, with none, say what it needs.
pub fn install(lua: &mut Lua, api: Option<&Arc<Api>>) -> Result<(), kahlua::Error> {
    let Some(api) = api else {
        let refuse = lua.load(
            "package.preload['stagehand/doubles'] = function()\n\
             \terror(\"stagehand doubles: `doubles = true` in stagehand.toml's [unit] reads the game's API from its install\", 2)\n\
             end\n",
            "stagehand-doubles",
        )?;
        lua.call(refuse, &[])?;
        return Ok(());
    };
    let shared = Value::Userdata(lua.heap_mut().new_userdata(api.clone())?);
    let natives = lua.create_table()?;
    let entries: [(&str, kahlua::NativeFn); 6] = [
        ("class", class),
        ("global", global),
        ("globals", globals),
        ("functions", functions),
        ("closest", closest),
        ("object", object),
    ];
    for (name, function) in entries {
        let function = lua.create_closure(name, function, &[shared])?;
        let key = Value::Str(lua.heap_mut().intern(name)?);
        lua.heap_mut().rawset(natives, key, Value::Function(function))?;
    }
    let library = lua.load(DOUBLES, "doubles.lua")?;
    let installer = lua.load(
        "local library, natives = ...\npackage.preload['stagehand/doubles'] = function() return library(natives) end\n",
        "stagehand-doubles",
    )?;
    lua.call(installer, &[library, Value::Table(natives)])?;
    Ok(())
}

fn api(ctx: &mut Ctx<'_>) -> Result<Arc<Api>, kahlua::Error> {
    match ctx.upvalue(0) {
        Value::Userdata(shared) => {
            ctx.heap().userdata::<Arc<Api>>(shared).cloned().ok_or_else(|| ctx.error_str("no API"))
        }
        _ => Err(ctx.error_str("the doubles' natives were registered without the API")),
    }
}

fn text(ctx: &mut Ctx<'_>, n: usize, function: &str) -> Result<String, kahlua::Error> {
    let s = ctx.check_str(n, function)?;
    Ok(ctx.heap().string(s).to_utf8_lossy())
}

/// A Lua array of strings.
fn list<'a>(ctx: &mut Ctx<'_>, items: impl IntoIterator<Item = &'a String>) -> Result<Value, kahlua::Error> {
    let table = ctx.heap().new_table()?;
    for (i, item) in items.into_iter().enumerate() {
        let value = Value::Str(ctx.heap().intern(item)?);
        ctx.heap().rawset(table, Value::Number((i + 1) as f64), value)?;
    }
    Ok(Value::Table(table))
}

/// A Lua set of strings: each name to true.
fn set<'a>(ctx: &mut Ctx<'_>, items: impl IntoIterator<Item = &'a String>) -> Result<Value, kahlua::Error> {
    let table = ctx.heap().new_table()?;
    for item in items {
        let key = Value::Str(ctx.heap().intern(item)?);
        ctx.heap().rawset(table, key, Value::Bool(true))?;
    }
    Ok(Value::Table(table))
}

fn field(ctx: &mut Ctx<'_>, table: kahlua::TableRef, name: &str, value: Value) -> Result<(), kahlua::Error> {
    let key = Value::Str(ctx.heap().intern(name)?);
    ctx.heap().rawset(table, key, value)
}

/// `class(name)`: `{ java, simple, unique, instance_of, methods, statics, fields, constructible, checked }` for the
/// class the game exposes by that simple or dotted name; nil, and the classes it could mean, for a name several have;
/// nil alone for none.
fn class(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let api = api(ctx)?;
    let name = text(ctx, 1, "class")?;
    let c = match api.class(&name) {
        Ok(c) => c,
        Err(many) => {
            ctx.push(Value::Nil)?;
            if many.is_empty() {
                return Ok(Ret::Values(1));
            }
            let names: Vec<String> = many.iter().map(|j| crate::game_api::dotted(j)).collect();
            let listed = list(ctx, &names)?;
            ctx.push(listed)?;
            return Ok(Ret::Values(2));
        }
    };
    let table = ctx.heap().new_table()?;
    let java = Value::Str(ctx.heap().intern(&c.java)?);
    field(ctx, table, "java", java)?;
    let simple = crate::game_api::simple_name(&c.java).to_string();
    let unique = api.names.get(&simple).is_some_and(|all| all.len() == 1);
    let simple = Value::Str(ctx.heap().intern(&simple)?);
    field(ctx, table, "simple", simple)?;
    field(ctx, table, "unique", Value::Bool(unique))?;
    let instance_of = set(ctx, &c.instance_of)?;
    field(ctx, table, "instance_of", instance_of)?;
    let methods = set(ctx, &c.methods)?;
    field(ctx, table, "methods", methods)?;
    let statics = set(ctx, &c.statics)?;
    field(ctx, table, "statics", statics)?;
    let fields = set(ctx, &c.fields)?;
    field(ctx, table, "fields", fields)?;
    field(ctx, table, "constructible", Value::Bool(c.constructible))?;
    field(ctx, table, "checked", Value::Bool(c.checked))?;
    ctx.push(Value::Table(table))?;
    Ok(Ret::Values(1))
}

/// `global(name)`: whether the game has a global of that name.
fn global(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let api = api(ctx)?;
    let name = text(ctx, 1, "global")?;
    ctx.push(Value::Bool(api.globals.contains(&name)))?;
    Ok(Ret::Values(1))
}

/// `globals()`: every global of the game, sorted.
fn globals(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let api = api(ctx)?;
    let all = list(ctx, &api.globals)?;
    ctx.push(all)?;
    Ok(Ret::Values(1))
}

/// `functions()`: the game's global functions, sorted: the globals that are not tables its Java sets.
fn functions(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let api = api(ctx)?;
    let all = list(ctx, &api.functions)?;
    ctx.push(all)?;
    Ok(Ret::Values(1))
}

/// `closest(kind, name)`: the names nearest a misspelt one, of `class`, `global` or `method:<Class>`.
fn closest(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let api = api(ctx)?;
    let kind = text(ctx, 1, "closest")?;
    let name = text(ctx, 2, "closest")?;
    let names: Vec<String> = match kind.as_str() {
        "class" => Api::closest(api.names.keys(), &name, 3),
        "global" => Api::closest(&api.globals, &name, 3),
        other => match other.strip_prefix("method:").and_then(|c| api.class(c).ok()) {
            Some(c) => Api::closest(&c.methods, &name, 3),
            None => Vec::new(),
        },
    };
    let found = list(ctx, &names)?;
    ctx.push(found)?;
    Ok(Ret::Values(1))
}

/// `object(meta)`: a new userdata whose metatable is `meta`, as the game's own Java objects are userdata to Lua.
fn object(ctx: &mut Ctx<'_>) -> Result<Ret, kahlua::Error> {
    let Value::Table(meta) = ctx.arg(1) else {
        return Err(ctx.error_str("object needs a metatable"));
    };
    let object = ctx.heap().new_userdata_with_metatable((), meta)?;
    ctx.push(Value::Userdata(object))?;
    Ok(Ret::Values(1))
}
