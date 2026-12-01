use super::*;

use crate::fake_game;

fn names(set: &BTreeSet<String>) -> Vec<&str> {
    set.iter().map(String::as_str).collect()
}

#[test]
fn the_api_is_what_the_games_exposer_gives_by_its_own_rules() {
    let dir = tempfile::tempdir().unwrap();
    fake_game::install(dir.path());
    let api = Api::read(&dir.path().join("projectzomboid.jar")).unwrap();
    // Worked out by hand from the fake install's own description (tests/support/fake_game.rs).
    assert_eq!(
        api.classes.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "fake/List",
            "zombie/Gadget",
            "zombie/Holder",
            "zombie/MapThing",
            "zombie/Secret",
            "zombie/inventory/Food",
            "zombie/inventory/Item",
            "zombie/scripting/ItemKey",
            "zombie/scripting/ItemKey$Food",
        ]
    );
    assert_eq!(names(&api.globals), ["Events", "Hook", "actual", "getPlayer", "getSpecificPlayer"]);
    assert_eq!(names(&api.functions), ["getPlayer", "getSpecificPlayer"]);
    let item = api.class("Item").unwrap();
    assert_eq!(item.java, "zombie/inventory/Item");
    let item_methods = [
        "access$000",
        "asDrink",
        "asFood",
        "equals",
        "getName",
        "getType",
        "getWeight",
        "hashCode",
        "name",
        "notifyAll",
        "plain",
        "toString",
    ];
    assert_eq!(names(&item.methods), item_methods);
    assert_eq!(names(&item.statics), ["create", "make"]);
    assert_eq!(names(&item.fields), ["COUNT", "LIMIT"]);
    assert!(item.constructible && item.checked && item.outside.is_empty());
    assert_eq!(names(&item.instance_of), ["Item"]);
    assert!(std::ptr::eq(api.class("zombie.inventory.Item").unwrap(), item), "by its full name too");
    // Food is two classes' simple name: only their full names say which.
    assert_eq!(api.class("Food").unwrap_err(), ["zombie/inventory/Food", "zombie/scripting/ItemKey$Food"]);
    let food = api.class("zombie.inventory.Food").unwrap();
    let mut food_methods = item_methods.to_vec();
    food_methods.push("getHunger");
    food_methods.sort();
    assert_eq!(names(&food.methods), food_methods);
    assert_eq!((names(&food.statics), names(&food.fields)), (vec!["create", "make"], vec!["COUNT", "LIMIT"]));
    assert!(food.constructible);
    assert_eq!(names(&food.instance_of), ["Food", "Item"]);
    let key_food = api.class("zombie.scripting.ItemKey.Food").unwrap();
    assert_eq!(names(&key_food.fields), ["APPLE"]);
    assert_eq!(names(&key_food.instance_of), ["ItemKey$Food"]);
    assert_eq!(names(&api.class("ItemKey").unwrap().fields), ["NAME"]);
    for absent in ["Drink", "Plain", "Thing", "DebugOnly"] {
        assert!(api.class(absent).is_err(), "{absent} is not exposed");
    }
    let holder = api.class("Holder").unwrap();
    assert!(!holder.checked && holder.constructible);
    assert_eq!(holder.outside, ["missing/Base"]);
    assert_eq!(names(&holder.methods), ["holds"]);
    let gadget = api.class("Gadget").unwrap();
    assert_eq!(names(&gadget.methods), ["spin"]);
    assert!(gadget.checked && !gadget.constructible);
    assert_eq!(
        names(&api.class("List").unwrap().methods),
        ["equals", "get", "hashCode", "notifyAll", "size", "toString"]
    );
    assert_eq!(names(&api.class("MapThing").unwrap().methods), ["equals", "hashCode", "mark", "notifyAll", "toString"]);
    let secret = api.class("Secret").unwrap();
    assert_eq!(names(&secret.methods), ["reveal"]);
    assert!(secret.statics.is_empty() && secret.fields.is_empty() && !secret.constructible);
    assert_eq!(api.unchecked(), (vec!["zombie/Holder"], BTreeSet::from(["missing/Base"])));
}

#[test]
fn without_the_games_runtime_its_supertypes_are_unchecked_and_objects_methods_are_the_languages() {
    let dir = tempfile::tempdir().unwrap();
    fake_game::install(dir.path());
    std::fs::remove_file(dir.path().join("jre64/lib/modules")).unwrap();
    let api = Api::read(&dir.path().join("projectzomboid.jar")).unwrap();
    let item = api.class("Item").unwrap();
    assert!(!item.checked);
    assert_eq!(item.outside, ["fake/Named"]);
    // Object's methods as the language has them, less those the exposer refuses.
    for m in ["equals", "getClass", "hashCode", "notifyAll", "toString", "getName", "asFood", "asDrink"] {
        assert!(item.methods.contains(m), "{m}");
    }
    assert!(!item.methods.contains("wait") && !item.methods.contains("notify"));
    assert!(!api.class("List").unwrap().checked, "the runtime's own class cannot be read without it");
}

#[test]
fn a_jimage_that_lies_about_its_size_is_refused_not_read_past_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("modules");
    let mut header = Vec::new();
    for word in [0xCAFE_DADAu32, 1, 0, 0x4000_0000, 0x4000_0000, 0x1000, 0x1000] {
        header.extend(word.to_le_bytes());
    }
    std::fs::write(&path, header).unwrap();
    assert!(Jimage::open(&path).is_err());
}

#[test]
fn names_are_read_as_javas_modified_utf8() {
    // U+10400 is written as its two surrogates, each in three bytes; NUL as C0 80.
    for (bytes, text) in [
        (&[0xED, 0xA0, 0x81, 0xED, 0xB0, 0x80][..], "\u{10400}"),
        (&[b'a', 0xC0, 0x80, b'b'], "a\0b"),
        ("getÉtat".as_bytes(), "getÉtat"),
        ("�".as_bytes(), "�"),
    ] {
        assert_eq!(modified_utf8(bytes).unwrap().as_str(), Some(text));
    }
    assert_eq!(modified_utf8(&[0xED, 0xA0, 0x80]).unwrap(), JavaText::Unpaired(".utf16:d800".into()));
    assert!(modified_utf8(&[0xC2, b'A']).is_err());
}

#[test]
fn code_is_read_by_the_jvms_own_instruction_lengths() {
    // ldc 5; tableswitch (padded, low 0, high 1); invokevirtual 7; wide iinc; ldc_w 9; getstatic 4; ifeq +3; return. A
    // byte inside the switch that looks like an invoke is never read as one; the ifeq at 39 jumps to 42.
    let mut code = vec![0x12, 5, 0xaa, 0];
    code.extend(0i32.to_be_bytes());
    code.extend(0i32.to_be_bytes());
    code.extend(1i32.to_be_bytes());
    code.extend([0, 0, 0, 0xb6, 0, 0, 0, 0xb6]);
    code.extend([0xb6, 0, 7, 0xc4, 0x84, 0, 1, 0, 1, 0x13, 0, 9, 0xb2, 0, 4, 0x99, 0, 3, 0xb1]);
    let found: Vec<Step> = steps(&code).unwrap().into_iter().map(|(_, s)| s).collect();
    assert_eq!(
        found,
        [
            Step::Load(5),
            Step::Other,
            Step::Call(7),
            Step::Other,
            Step::Load(9),
            Step::GetStatic(4),
            Step::IfZero(42),
            Step::Other
        ]
    );
    // Code that ends inside an instruction is refused, and so are shapes the JVM's verifier refuses: a wide nop, and a
    // tableswitch from 1 to 0.
    assert!(steps(&[0x10]).is_err());
    assert!(steps(&[0xb6, 0]).is_err());
    assert!(instructions(&[0xc4, 0x00, 0, 0]).is_err());
    let mut empty_switch = vec![0xaa, 0, 0, 0];
    for v in [0i32, 1, 0] {
        empty_switch.extend(v.to_be_bytes());
    }
    assert!(instructions(&empty_switch).is_err());
}

#[test]
fn a_long_in_the_pools_last_slot_is_refused() {
    // Two slots declared (the unused zeroth and one more), and a long that would need a third.
    let mut bytes = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 61, 0, 2, 5];
    bytes.extend(7i64.to_be_bytes());
    assert!(parse_class(&bytes).err().unwrap().to_string().contains("last slot"));
}

#[test]
fn an_annotation_nested_without_end_is_refused_not_followed_down_the_stack() {
    // An array value holding an array value, a thousand deep.
    let mut bytes = Vec::new();
    for _ in 0..1000 {
        bytes.extend([b'[', 0, 1]);
    }
    let mut r = Reader { bytes: &bytes, at: 0 };
    assert!(skip_value(&mut r).is_err());
}

#[test]
fn a_misspelt_name_is_answered_with_the_nearest_ones() {
    let names: Vec<String> = ["getFullType", "getType", "getName", "getWeight"].iter().map(|s| s.to_string()).collect();
    assert_eq!(Api::closest(&names, "getFullTyp", 3), ["getFullType"]);
    assert_eq!(Api::closest(&names, "gettype", 3)[0], "getType");
    assert!(Api::closest(&names, "somethingElse", 3).is_empty());
}

#[test]
fn the_installed_games_api_holds_what_its_modders_know() {
    let Some(game) = crate::game::find(None).ok() else {
        eprintln!("skipped: no installed game");
        return;
    };
    let api = Api::read(&game.jar).unwrap();
    // From the game's modding documentation: IsoPlayer is an IsoGameCharacter and an IsoObject; getX is
    // IsoMovingObject's; InventoryItem has getFullType; getPlayer and getSpecificPlayer are global functions, and
    // Events a global the game's Java sets. Kahlua's exposer refuses Object's wait and notify.
    let player = api.class("IsoPlayer").unwrap();
    for super_name in ["IsoGameCharacter", "IsoObject"] {
        assert!(player.instance_of.contains(super_name), "{super_name}");
    }
    // The game's exposer exposes only what it is handed: IsoLivingCharacter, between IsoPlayer and IsoGameCharacter, is
    // not handed over, so its instanceof does not know it.
    assert!(!player.instance_of.contains("IsoLivingCharacter"));
    assert!(player.methods.contains("getX") && player.checked);
    assert!(!player.methods.contains("wait") && !player.methods.contains("notify"));
    assert!(api.class("InventoryItem").unwrap().methods.contains("getFullType"));
    let list = api.class("ArrayList").unwrap();
    assert!(list.methods.contains("size") && list.checked && list.constructible);
    for global in ["getPlayer", "getSpecificPlayer", "Events"] {
        assert!(api.globals.contains(global), "{global}");
    }
}
