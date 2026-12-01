//! Scalar assignments in the installed Item.DoParam. Recognize the key comparison, conversion,
//! field write and exit together. A field also written by a different path has no independent value.
use super::Scalar;
use crate::game_api::{ClassFile, Constant, Loader, code, instructions};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Parameters {
    pub scalars: HashMap<String, Scalar>,
    pub inputs: HashMap<String, Scalar>,
    pub materials: HashSet<String>,
    pub minimum_capacity: Option<f32>,
    pub known: HashSet<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Op<'a> {
    This,
    Key,
    Value,
    Text(&'a str),
    Call(&'a str, &'a str),
    Set(&'a str, &'a str),
    Get(&'a str, &'a str),
    Numeric,
    FloatZero,
    CompareFloat,
    IfNonnegativeExit,
    IfZero(usize),
    Exit,
    Other,
}

fn target(bytes: &[u8], pc: usize) -> Option<usize> {
    let offset = i16::from_be_bytes(bytes.get(pc + 1..pc + 3)?.try_into().ok()?);
    pc.checked_add_signed(isize::from(offset))
}

fn jumps_to_return(bytes: &[u8], pc: usize) -> bool {
    let Some(dst) = target(bytes, pc) else { return false };
    match bytes.get(dst) {
        Some(0xb1) => true,
        Some(0xa7) => target(bytes, dst).and_then(|at| bytes.get(at)) == Some(&0xb1),
        _ => false,
    }
}

fn decode<'a>(class: &'a ClassFile, bytes: &[u8]) -> Result<Vec<(usize, Op<'a>)>> {
    let word = |pc: usize| u16::from_be_bytes([bytes[pc + 1], bytes[pc + 2]]);
    instructions(bytes)?
        .into_iter()
        .map(|(pc, op)| {
            Ok((
                pc,
                match op {
                    0x02..=0x0a
                    | 0x0c..=0x11
                    | 0x15..=0x18
                    | 0x1a..=0x29
                    | 0x36..=0x39
                    | 0x3b..=0x4a
                    | 0x60..=0x6b
                    | 0x6e..=0x6f
                    | 0x76..=0x93
                    | 0x94..=0x95
                    | 0x97..=0x98
                    | 0x9a..=0x9b
                    | 0x9d..=0xa4 => Op::Numeric,
                    0x2a => Op::This,
                    0x2b => Op::Key,
                    0x2c => Op::Value,
                    0x12 | 0x13 => class
                        .string(if op == 0x12 { bytes[pc + 1].into() } else { word(pc) })
                        .map_or(Op::Numeric, Op::Text),
                    0xb6 | 0xb8 => {
                        let cp = word(pc);
                        match (class.method_owner(cp), class.method_name(cp)) {
                            (Some(owner), Some(name)) => Op::Call(owner, name),
                            _ => Op::Other,
                        }
                    }
                    0xb5 => class.field(word(pc)).map_or(Op::Other, |(owner, name)| Op::Set(owner, name)),
                    0x99 => Op::IfZero(
                        pc.checked_add_signed(isize::from(word(pc) as i16)).context("invalid Item.DoParam branch")?,
                    ),
                    0xb1 => Op::Exit,
                    0xa7 if jumps_to_return(bytes, pc) => Op::Exit,
                    0x9c if jumps_to_return(bytes, pc) => Op::IfNonnegativeExit,
                    0x0b => Op::FloatZero,
                    0x96 => Op::CompareFloat,
                    0xb4 => class.field(word(pc)).map_or(Op::Other, |(owner, name)| Op::Get(owner, name)),
                    _ => Op::Other,
                },
            ))
        })
        .collect()
}

fn assignment<'a>(ops: &[Op<'a>]) -> Option<(&'a str, &'a str, Scalar)> {
    use Op::*;
    let [This, Value, rest @ ..] = ops else { return None };
    let rest = rest.strip_prefix(&[Call("java/lang/String", "trim")]).unwrap_or(rest);
    let (scalar, store) = match rest {
        [Set(_, _), Exit] => (Scalar::Text, rest),
        [Call("java/lang/Float", "parseFloat"), tail @ ..] => (Scalar::Float, tail),
        [Call("java/lang/Integer", "parseInt"), tail @ ..] => (Scalar::Int, tail),
        [Call("java/lang/Boolean", "parseBoolean"), tail @ ..]
        | [Text("true"), Call("java/lang/String", "equalsIgnoreCase"), tail @ ..] => (Scalar::Bool, tail),
        _ => return None,
    };
    match store {
        [Set(owner, field), Exit] => Some((owner, field, scalar)),
        [
            Set(owner, field),
            This,
            Get(read_owner, read_field),
            FloatZero,
            CompareFloat,
            IfNonnegativeExit,
            This,
            FloatZero,
            Set(write_owner, write_field),
            Exit,
        ] if scalar == Scalar::Float
            && (owner, field) == (read_owner, read_field)
            && (owner, field) == (write_owner, write_field) =>
        {
            Some((owner, field, Scalar::NonnegativeFloat))
        }
        _ => None,
    }
}

/// An assignment can be safe to load even when two keys write its field, or when its
/// conversion includes arithmetic, boxing or a clamp. Reject unfamiliar operations.
fn input(ops: &[Op<'_>]) -> Option<Scalar> {
    use Op::*;
    let mut input = Scalar::Text;
    for op in ops {
        match op {
            This
            | Value
            | Numeric
            | FloatZero
            | CompareFloat
            | IfNonnegativeExit
            | IfZero(_)
            | Exit
            | Set("zombie/scripting/objects/Item", _)
            | Get("zombie/scripting/objects/Item", _)
            | Text(_)
            | Call("java/lang/String", "trim" | "equalsIgnoreCase" | "equals")
            | Call("java/lang/Boolean", "parseBoolean" | "valueOf")
            | Call("java/lang/Math", "min" | "max")
            | Call("zombie/util/StringUtils", "discardNullOrWhitespace") => {}
            Call("java/lang/Integer", "parseInt") => input = Scalar::Int,
            Call("java/lang/Float", "parseFloat") => input = Scalar::Float,
            _ => return None,
        }
    }
    Some(input)
}

/// FluidUtil.getMinContainerCapacity on this install is a float constant returned directly.
fn minimum_capacity(class: &ClassFile) -> Option<f32> {
    let method = class.methods.iter().find(|m| m.name == "getMinContainerCapacity" && m.descriptor == "()F")?;
    let index = match code(method)? {
        [op @ 0x0b..=0x0d, 0xae] => return Some(f32::from(*op - 0x0b)),
        [0x12, i, 0xae] => u16::from(*i),
        [0x13, a, b, 0xae] => u16::from_be_bytes([*a, *b]),
        _ => return None,
    };
    match class.pool.get(usize::from(index))? {
        Constant::Float(bits) => Some(f32::from_bits(*bits)).filter(|f| f.is_finite()),
        _ => None,
    }
}
/// Count writes outside the decoded parameter branch. Constructors and reset run before
/// loading; a setter exposed to Lua matters here only if the script loader calls it.
fn other_writes<'a>(
    item: &'a ClassFile,
    dispatch: &crate::game_api::Member,
    writes: &mut HashMap<(&'a str, &'a str), usize>,
) -> Result<()> {
    let mut pending: Vec<_> = item
        .methods
        .iter()
        .filter(|m| !m.name.starts_with("set") && !matches!(m.name.as_str(), "<init>" | "<clinit>" | "reset"))
        .collect();
    let mut visited = HashSet::new();
    while let Some(method) = pending.pop() {
        if !visited.insert((&method.name, &method.descriptor)) {
            continue;
        }
        let Some(bytes) = code(method) else { continue };
        for (pc, opcode) in instructions(bytes)? {
            match opcode {
                0xb5 if !std::ptr::eq(method, dispatch) => {
                    let i = u16::from_be_bytes([bytes[pc + 1], bytes[pc + 2]]);
                    if let Some((owner, field)) = item.field(i) {
                        // InstanceItem writes this only for moveables, whose weight item() refuses.
                        if method.name == "InstanceItem" && owner == item.name && field == "actualWeight" {
                            continue;
                        }
                        *writes.entry((owner, field)).or_default() += 1;
                    }
                }
                0xb6..=0xb9 => {
                    let i = u16::from_be_bytes([bytes[pc + 1], bytes[pc + 2]]);
                    if item.method_owner(i) == Some(item.name.as_str())
                        && let Some(callee) = item.method_name(i)
                        && callee.starts_with("set")
                    {
                        pending.extend(item.methods.iter().filter(|m| m.name == callee));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

impl Parameters {
    pub fn read(loader: &mut Loader) -> Result<Self> {
        let item = loader.read("zombie/scripting/objects/Item")?.context("the game has no item script loader")?;
        let method = item
            .methods
            .iter()
            .find(|m| m.name == "DoParam" && m.descriptor == "(Ljava/lang/String;Ljava/lang/String;)V")
            .context("the game has no two-argument Item.DoParam")?;
        let ops = decode(&item, code(method).context("Item.DoParam has no bytecode")?)?;
        let mut result = Self {
            minimum_capacity: loader
                .read("zombie/entity/components/fluids/FluidUtil")?
                .as_deref()
                .and_then(minimum_capacity),
            ..Self::default()
        };

        let materials =
            loader.read("zombie/iso/enums/MaterialType")?.context("the game has no durability material types")?;
        result.materials.extend(materials.fields.iter().filter(|f| f.access & 0x4000 != 0).map(|f| f.name.clone()));

        // The attribute dispatch precedes the string comparison chain. Its registered names are
        // loaded in the initializer; counting all of its strings conservatively includes descriptions.
        let attrs = loader
            .read("zombie/entity/components/attributes/Attribute")?
            .context("the game has no Attribute dispatch")?;
        let mut attributes = HashSet::new();
        for m in attrs.methods.iter().filter(|m| m.name == "<clinit>") {
            for (_, op) in decode(&attrs, code(m).context("Attribute initializer has no code")?)? {
                if let Op::Text(t) = op {
                    attributes.insert(t.to_ascii_lowercase());
                }
            }
        }
        // AttributesScript.parseKeyValue stores its argument as a string.
        result.inputs.extend(attributes.iter().map(|key| (key.clone(), Scalar::Text)));
        result.known.extend(attributes.iter().cloned());
        let mut writes = HashMap::new();
        for &(_, op) in &ops {
            if let Op::Set(owner, name) = op {
                *writes.entry((owner, name)).or_insert(0usize) += 1;
            }
            if let Op::Text(t) = op {
                result.known.insert(t.to_ascii_lowercase());
            }
        }
        other_writes(&item, method, &mut writes)?;
        let steps: Vec<_> = ops.iter().map(|&(_, op)| op).collect();
        let mut assignments: HashMap<_, Vec<_>> = HashMap::new();
        let mut first = HashMap::new();
        for (i, op) in steps.iter().enumerate() {
            if *op != Op::Key {
                continue;
            }
            let mut start = i + 1;
            if steps.get(start) == Some(&Op::Call("java/lang/String", "trim")) {
                start += 1;
            }
            let [Op::Text(key), Op::Call("java/lang/String", "equalsIgnoreCase"), Op::IfZero(target), ..] =
                &steps[start..]
            else {
                continue;
            };
            let Ok(end) = ops.binary_search_by_key(target, |(pc, _)| *pc) else { continue };
            let Some(branch) = steps.get(start + 3..end) else { continue };
            let scalar_assignment = assignment(branch);
            // An earlier matching else-if owns the key, even if a later comparison would
            // store a different type or field. Still count all field writes conservatively.
            if let std::collections::hash_map::Entry::Vacant(slot) = first.entry(key.to_ascii_lowercase()) {
                slot.insert(scalar_assignment);
                if let Some(ty) = input(branch) {
                    result.inputs.insert(key.to_ascii_lowercase(), ty);
                }
            }
            if let Some((owner, name, scalar)) = scalar_assignment {
                assignments.entry((owner, name)).or_default().push((key.to_ascii_lowercase(), scalar));
            }
        }
        for (field, branches) in assignments {
            let (key, scalar) = &branches[0];
            let expected_writes = branches.len() * if *scalar == Scalar::NonnegativeFloat { 2 } else { 1 };
            if writes.get(&field) == Some(&expected_writes)
                && branches.iter().all(|b| b == &branches[0])
                && first.get(key) == Some(&Some((field.0, field.1, *scalar)))
                && !attributes.contains(key)
            {
                result.scalars.insert(key.clone(), *scalar);
            }
        }
        if result.scalars.is_empty() {
            bail!("the game's Item.DoParam has no recognized scalar assignment branches");
        }
        Ok(result)
    }
}
