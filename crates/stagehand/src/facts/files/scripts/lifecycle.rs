//! Virtual load hooks can be inherited, introduced or removed on a game update. Record the
//! hierarchy and the bodies it declares, including a superclass body an override calls via super.
use crate::facts::fingerprint_with_identity;
use crate::game_api::{Loader, code, instructions};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub(in crate::facts) const ITEM: &str = "zombie.scripting.objects.Item.<load-hooks>";
pub(in crate::facts) const RECIPE: &str = "zombie.scripting.objects.EvolvedRecipe.<load-hooks>";

/// The manager and module construct a concrete collection/bucket and register it before
/// assigning it to their items or evolvedRecipes field. The anonymous class number can move.
fn bucket(loader: &mut Loader, owner: &str, field: &str, register: &str) -> Result<String> {
    let class = loader.read(owner)?.with_context(|| format!("missing script bucket owner {owner}"))?;
    let mut found = BTreeSet::new();
    for constructor in class.methods.iter().filter(|m| m.name == "<init>") {
        let bytes = code(constructor).context("script bucket constructor has no code")?;
        let ins = instructions(bytes)?;
        let cp = |pc: usize| u16::from_be_bytes([bytes[pc + 1], bytes[pc + 2]]);
        for (i, &(pc, op)) in ins.iter().enumerate() {
            if op != 0xb5 || class.field(cp(pc)) != Some((owner, field)) {
                continue;
            }
            if i >= 2 {
                let (make, make_op) = ins[i - 2];
                let (add, add_op) = ins[i - 1];
                if make_op == 0xb7
                    && class.method_name(cp(make)) == Some("<init>")
                    && add_op == 0xb6
                    && class.method_owner(cp(add)) == Some(owner)
                    && class.method_name(cp(add)) == Some(register)
                    && let Some(implementation) = class.method_owner(cp(make))
                {
                    found.insert(implementation.to_owned());
                    continue;
                }
            }
            bail!("unrecognized load bucket assignment to {owner}.{field}");
        }
    }
    if found.len() != 1 {
        bail!("expected one load bucket type for {owner}.{field}");
    }
    found.pop_first().context("missing script bucket implementation")
}

const ENTITY_HOOKS: &[&str] =
    &["InitLoadPP", "PreReload", "reset", "OnScriptsLoaded", "OnLoadedAfterLua", "OnPostWorldDictionaryInit"];
const BUCKET_HOOKS: &[&str] = &[
    "<init>",
    "getBucketFromModule",
    "getFromManager",
    "getFromModule",
    "createInstance",
    "registerModule",
    "onScriptLoad",
    "onSortAllScripts",
    "getAllScripts",
    "CreateFromTokenPP",
    "LoadScripts",
    "PreReloadScripts",
    "PostLoadScripts",
    "OnScriptsLoaded",
    "OnLoadedAfterLua",
    "OnPostTileDefinitions",
    "OnPostWorldDictionaryInit",
];

fn hierarchy(
    loader: &mut Loader,
    root: &str,
    role: Option<&str>,
    hooks: &[&str],
    digest: &mut Sha256,
    methods: &mut BTreeMap<String, (String, bool)>,
) -> Result<()> {
    let mut next = Some(root.to_owned());
    let mut visited = HashSet::new();
    while let Some(name) = next {
        if name == "java/lang/Object" {
            break;
        }
        if !visited.insert(name.clone()) {
            bail!("cyclic script lifecycle hierarchy at {name}");
        }
        let class = loader.read(&name)?.with_context(|| format!("missing script lifecycle class {name}"))?;
        let anonymous = role.is_some()
            && name == root
            && name.rsplit_once('$').is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let identity = role.filter(|_| anonymous).unwrap_or(&name);
        digest.update(identity.as_bytes());
        digest.update(b"\n");
        for method in class.methods.iter().filter(|m| hooks.contains(&m.name.as_str())) {
            methods.insert(
                format!("{identity}.{}", method.name),
                (format!("{}.{}", name.replace('/', "."), method.name), anonymous),
            );
        }
        next = class.super_class.clone();
    }
    digest.update(b"\n");
    Ok(())
}

pub(in crate::facts) fn hash(loader: &mut Loader, spec: &str) -> Result<Option<String>> {
    let (field, roots): (&str, &[&str]) = match spec {
        ITEM => (
            "items",
            &[
                "zombie/scripting/objects/Item",
                "zombie/scripting/entity/components/attributes/AttributesScript",
                "zombie/scripting/entity/components/fluids/FluidContainerScript",
                "zombie/scripting/entity/components/contextmenuconfig/ContextMenuConfigScript",
                "zombie/entity/components/combat/DurabilityScript",
            ],
        ),
        RECIPE => ("evolvedRecipes", &["zombie/scripting/objects/EvolvedRecipe"]),
        _ => bail!("unknown script lifecycle {spec}"),
    };
    let mut digest = Sha256::new();
    let mut methods = BTreeMap::new();
    for (owner, register) in [
        ("zombie/scripting/ScriptManager", "addBucketCollection"),
        ("zombie/scripting/objects/ScriptModule", "addBucket"),
    ] {
        let root = bucket(loader, owner, field, register)?;
        hierarchy(loader, &root, Some(&format!("{owner}.{field}")), BUCKET_HOOKS, &mut digest, &mut methods)?;
    }
    for root in roots {
        hierarchy(loader, root, None, ENTITY_HOOKS, &mut digest, &mut methods)?;
    }
    for (identity, (method, anonymous)) in methods {
        let hash = fingerprint_with_identity(loader, &method, anonymous)?
            .with_context(|| format!("missing lifecycle method {method}"))?;
        digest.update(identity.as_bytes());
        digest.update(b" ");
        digest.update(hash.as_bytes());
        digest.update(b"\n");
    }
    Ok(Some(crate::facts::short_hash(&digest.finalize())))
}
