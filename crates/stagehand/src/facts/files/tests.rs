use super::scripts::{parse_script, strip_comments};
use super::*;
use crate::fake_game;

/// A media folder of these files, beside where the jar would be.
fn media(files: &[(&str, &str)]) -> (tempfile::TempDir, Media) {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let full = dir.path().join("media").join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    let media = Media::beside(&dir.path().join("projectzomboid.jar"));
    (dir, media)
}

fn merged(child: &str, parent: &str) -> Element {
    resolve(&parse_xml(child).unwrap(), &parse_xml(parent).unwrap()).unwrap()
}

fn texts(e: &Element) -> Vec<String> {
    e.elements().map(|c| format!("{}={}", c.tag, c.value().unwrap_or_else(|_| "<elements>".into()))).collect()
}

#[test]
fn a_child_is_laid_over_its_parent_as_the_games_resolve_does() {
    // A child that is only text replaces its parent's; the parent's attributes come first, each replaced or joined.
    let e = merged(r#"<a q="2" r="3"><b>2</b></a>"#, r#"<a p="1" q="1"><b>1</b><c>1</c></a>"#);
    assert_eq!(e.attributes, [("p".into(), "1".into()), ("q".into(), "2".into()), ("r".into(), "3".into())]);
    assert_eq!(texts(&e), ["b=2", "c=1"]);
    // By x_name, in the parent's order; a child's element that matches none comes last.
    let e = merged(
        r#"<n><e x_name="y"><v>3</v></e><e x_name="z"><v>4</v></e></n>"#,
        r#"<n><e x_name="x"><v>1</v></e><e x_name="y"><v>2</v><w>9</w></e></n>"#,
    );
    let events: Vec<Vec<String>> = e.elements().map(texts).collect();
    assert_eq!(events, [vec!["v=1"], vec!["v=3", "w=9"], vec!["v=4"]]);
    // Without an x_name, by the place among elements of its tag, and that counts named ones: the child's first <e>
    // is laid over the parent's named first <e>, which keeps its attribute.
    let e = merged(r#"<n><e><v>2</v></e></n>"#, r#"<n><e x_name="k"><v>1</v><w>1</w></e><e><v>5</v></e></n>"#);
    assert_eq!(e.elements().map(texts).collect::<Vec<_>>(), [vec!["v=2", "w=1"], vec!["v=5"]]);
    assert_eq!(e.elements().next().unwrap().attribute("x_name"), "k");
    // A child holding a comment, or only blank text, is not only text: it is merged, and having no elements of its
    // own it keeps none of its text, so it reads as the parent's elements (here none).
    let e = merged("<a><b><!-- note -->2</b><c> </c></a>", "<a><b>1</b><c>1</c></a>");
    assert_eq!(texts(&e), ["b=", "c="]);
}

#[test]
fn a_file_is_read_with_its_include_and_what_it_extends() {
    let (_dir, mut m) = media(&[
        ("AnimSets/p/Base.xml", "<animNode><m_Name>Base</m_Name><m_Speed>0.8</m_Speed></animNode>"),
        (
            "AnimSets/p/sub/Child.xml",
            r#"<animNode x_extends="../bASE.xml" x_include="Inc.xml"><m_Name>Child</m_Name></animNode>"#,
        ),
        ("AnimSets/p/sub/Inc.xml", "<animNode><m_Priority>4</m_Priority></animNode>"),
        ("AnimSets/p/sub/Other.xml", r#"<other x_include="Inc.xml"><m_Name>Other</m_Name></other>"#),
        ("AnimSets/p/ByGuid.xml", r#"<animNode x_extends="GAME-0B1C-guid"><m_Name>ByGuid</m_Name></animNode>"#),
        ("AnimSets/p/Loop1.xml", r#"<animNode x_extends="Loop2.xml"/>"#),
        ("AnimSets/p/Loop2.xml", r#"<animNode x_extends="Loop1.xml"/>"#),
        (
            "fileGuidTable.xml",
            "<fileGuidTable><files><path>media/AnimSets/p/Base.xml</path><guid>0b1c-guid</guid></files></fileGuidTable>",
        ),
    ]);
    // The include's elements before its own, then all laid over the parent's.
    let child = m.read_xml(&m.dir.join("AnimSets/p/sub/Child.xml"), 0).unwrap();
    assert_eq!(texts(&child), ["m_Name=Child", "m_Speed=0.8", "m_Priority=4"]);
    // An include whose root is another element is not taken.
    let other = m.read_xml(&m.dir.join("AnimSets/p/sub/Other.xml"), 0).unwrap();
    assert_eq!(texts(&other), ["m_Name=Other"]);
    assert_eq!(m.xml_value("AnimSets/p/ByGuid.xml", "m_Speed").unwrap(), "0.8");
    let err = m.xml_value("AnimSets/p/Loop1.xml", "m_Name").unwrap_err();
    assert!(format!("{err:#}").contains("files deep (a cycle?)"), "{err:#}");
}

#[test]
fn xml_merge_keys_and_dom_boundaries_follow_the_game() {
    // PZXmlUtil.resolve yields [c][b]. Index one has implicit key "node_1", distinct from x_name="1".
    let e = merged("<n><e>c</e></n>", "<n><e x_name='1'>a</e><e>b</e></n>");
    assert_eq!(texts(&e), ["e=c", "e=b"]);
    let child = parse_xml("<n><e>u</e><e>v</e></n>").unwrap();
    let parent = parse_xml("<n><e x_name='e'>a</e><e x_name='e'>b</e><e>c</e></n>").unwrap();
    assert!(resolve(&child, &parent).unwrap_err().to_string().contains("ambiguous XML merge"));
    assert!(parse_xml("<n> <![CDATA[x]]></n>").unwrap_err().to_string().contains("CDATA"));
    assert!(parse_xml("<n xmlns:p='urn:test'><p:e/></n>").unwrap_err().to_string().contains("namespaces"));
}

#[test]
fn xml_lookup_refuses_ambiguous_or_external_sources() {
    let (_dir, mut m) = media(&[("parent.xml", "<n><v>1</v></n>"), ("child.xml", "<n x_extends='../outside.xml'/>")]);
    assert!(m.xml_value("child.xml", "v").unwrap_err().to_string().contains("escapes"));
    assert!(m.xml_value("../outside.xml", "v").unwrap_err().to_string().contains("escapes"));
    assert!(m.xml_value(m.dir.join("parent.xml").to_str().unwrap(), "v").unwrap_err().to_string().contains("relative"));
    let scalar = parse_xml("<animNode><m_Priority>12</m_Priority><m_Priority>99</m_Priority></animNode>").unwrap();
    assert!(select(&scalar, "m_Priority[0]").unwrap_err().to_string().contains("repeated scalar"));
    let events = parse_xml("<n><e><k>a</k><k>b</k><v>1</v></e></n>").unwrap();
    assert!(select(&events, "e[k=a]/v").unwrap_err().to_string().contains("predicate values"));
}

#[test]
fn a_path_comes_to_one_element() {
    let root = parse_xml("<n><e><k>A</k><v>1</v></e><e><k>B</k><v>2</v></e><s>  0.5 </s><g><x>1</x></g></n>").unwrap();
    assert_eq!(select(&root, "e[1]/v").unwrap(), "2");
    assert_eq!(select(&root, "e[k=A]/v").unwrap(), "1");
    assert_eq!(select(&root, "s").unwrap(), "  0.5 ");
    let err = |path: &str| select(&root, path).unwrap_err().to_string();
    assert!(err("e/v").contains("e matches 2 elements in <n>"));
    assert!(err("e[k=C]").contains("matches nothing"));
    assert!(err("e[2]").contains("matches nothing"));
    assert!(err("g").contains("holds elements"));
    assert!(err("e[k").contains("no closing ]"));
    assert!(err("e[x]").contains("neither an index nor child=text"));
}

#[test]
fn xml_facts_use_the_bound_type_and_animnode_event_order() {
    let (dir, mut media) = media(&[
        (
            "AnimSets/player/state/Node.xml",
            "<animNode><m_Name> 123 </m_Name><m_SpeedScale>0.80</m_SpeedScale>\
        <m_Events><m_EventName>Late</m_EventName><m_TimePc>0.8</m_TimePc><m_ParameterValue>12</m_ParameterValue></m_Events>\
        <m_Events><m_EventName>Early</m_EventName><m_TimePc>0.33</m_TimePc></m_Events><Legacy>5</Legacy></animNode>",
        ),
        (
            "AnimSets/player/state/Bad.xml",
            "<animNode><m_Name>GoodName</m_Name><m_Events><m_EventName>SetVariable</m_EventName></m_Events></animNode>",
        ),
        ("AnimSets/Defaults.xml", "<Defaults><MotionScale>1.6</MotionScale></Defaults>"),
        ("misc.xml", "<unknown><v>1</v></unknown>"),
    ]);
    fake_game::facts_install(dir.path(), 0, None);
    let mut loader = crate::game_api::Loader::open(&dir.path().join("projectzomboid.jar")).unwrap();
    let file = "AnimSets/player/state/Node.xml";
    media.xml_binding_fingerprint(&mut loader).unwrap().unwrap();
    let mut literal = |file, path, kind| media.xml_literal(file, path, kind);
    assert_eq!(literal(file, "m_Name", None).unwrap(), r#"" 123 ""#);
    assert_eq!(literal(file, "m_SpeedScale", None).unwrap(), r#""0.80""#);
    assert_eq!(literal(file, "m_Events[0]/m_TimePc", None).unwrap(), "0.33000001311302185");
    assert_eq!(literal(file, "m_Events[m_EventName=Late]/m_ParameterValue", None).unwrap(), r#""12""#);
    assert!(format!("{:#}", literal(file, "Legacy", Some("string")).unwrap_err()).contains("no verified JAXB field"));
    assert!(
        format!("{:#}", literal("AnimSets/player/state/Bad.xml", "m_Name", None).unwrap_err())
            .contains("parameter of SetVariable")
    );
    assert!(
        format!("{:#}", literal("AnimSets/Defaults.xml", "MotionScale", None).unwrap_err())
            .contains("requires RotationScale")
    );
    assert!(
        format!("{:#}", literal("misc.xml", "v", Some("number")).unwrap_err()).contains("no verified XML game loader")
    );
}

#[test]
fn animnode_parse_failures_prevent_reading_an_unrelated_field() {
    let install = std::env::var_os("PZ_GAME_DIR").map(PathBuf::from);
    let jar = match crate::lua::game_jar(install.as_deref()) {
        Ok(jar) => jar,
        Err(error) if install.is_none() => {
            eprintln!("skipped installed AnimNode regression: {error:#}");
            return;
        }
        Err(error) => panic!("configured game unavailable: {error:#}"),
    };
    let mut loader = crate::game_api::Loader::open(&jar).unwrap();
    let file = "AnimSets/player/test/Node.xml";
    // These bodies throw in the installed AnimNode.Parse, before it returns the node's name.
    for (body, reason) in [
        ("<m_2DBlendTri/>", "missing triangle reference"),
        (
            "<m_2DBlends referenceID='1'/><m_2DBlendTri><node1>1</node1><node2>7</node2><node3>1</node3></m_2DBlendTri>",
            "unknown blend ID",
        ),
        ("<m_Conditions><m_Type>bogus</m_Type><m_Value>3</m_Value></m_Conditions>", "valid condition type"),
        ("<m_Conditions><m_StringValue>$this</m_StringValue></m_Conditions>", "regex substitution"),
    ] {
        let xml = format!("<animNode><m_Name>$bad</m_Name>{body}</animNode>");
        let (_dir, mut media) = media(&[(file, &xml)]);
        media.xml_binding_fingerprint(&mut loader).unwrap().unwrap();
        let error = media.xml_literal(file, "m_Name", None).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
}

#[test]
fn comments_are_stripped_and_blocks_read_as_the_games_parser_does() {
    let stripped = |s: &str| String::from_utf16(&strip_comments(s)).unwrap();
    // A comment inside a comment goes with it; two comments each go; a lone opener or closer stays.
    assert_eq!(stripped("a /* x /* y */ z */ b"), "a  b");
    assert_eq!(stripped("a /* 1 */ b /* 2 */ c"), "a  b  c");
    assert_eq!(stripped("a /* open"), "a /* open");
    assert_eq!(stripped("close */ a"), "close */ a");
    // A value after the block's last comma is dropped.
    let b = parse_script("item X { A = 1, B = 2 }");
    assert_eq!(b.children[0].kind, "item");
    assert_eq!(b.children[0].id.as_deref(), Some("X"));
    assert_eq!(b.children[0].values, [" A = 1"]);
    // The character after a block's } is passed over but still begins the next value (readBlock sets its start there
    // before stepping on): after `}}` the outer block is still open, and takes the second } and what follows.
    let b = parse_script("outer { inner {}} after, ");
    assert!(b.values.is_empty());
    assert_eq!(b.children[0].values, ["} after"]);
    assert_eq!(b.children[0].children[0].kind, "inner");
}

#[test]
fn script_tokens_restart_at_offset_zero_when_the_game_does() {
    let mut parsed = Vec::new();
    super::scripts::tokens("}{{}{", |token| {
        parsed.push(token.to_owned());
        Ok(())
    })
    .unwrap();
    // ScriptParser.parseTokens, called on the same input from the installed game jar.
    assert_eq!(parsed, ["}", "{{}", "{"]);
    assert!(super::scripts::tokens("a{{}", |_| Ok(())).unwrap_err().to_string().contains("cannot make progress"));
}

#[test]
fn script_values_follow_their_object_loader() {
    let (dir, mut m) = media(&[
        (
            "scripts/a.txt",
            "module Base { item Axe { MaxDamage = 1.0, maxdamage = 2.0=ignored, Weight=-3, SwingAnim=Bat, StaticModel=MapInHand, MagazineType=9mmClip, AimingMod=5, SwingSound=123, component FluidContainer { Capacity=13, } } item Twice { Weight=1, } item Bad { Flag, MaxDamage=4, } item Sound {SoundMap=A B, SoundMap=C D,}}module Other {item Axe {MaxDamage=9,}}",
        ),
        (
            "scripts/edges.txt",
            "module Base { item SmallBottle { MaxDamage=3, component FluidContainer { Capacity=0.01, Fluids { fluid=Water:1.0, } } } item Old { OBSOLETE=true, MaxDamage=5, } item Moveable {ItemType=base:moveable, Weight=3,} item Broken { MaxDamage=4, EvolvedRecipe=Salad:bad, }}",
        ),
        (
            "scripts/sub/b.txt",
            "module Base { item Twice { Weight=2, } evolvedrecipe Stir fry { BaseItem=Base.Pan, MaxItems=4, Cookable=false } }",
        ),
    ]);
    fake_game::facts_install(dir.path(), 0, None);
    let mut loader = crate::game_api::Loader::open(&dir.path().join("projectzomboid.jar")).unwrap();
    m.scripts.read_parameters(&mut loader).unwrap();
    for name in [
        "Base.Axe",
        "Other.Axe",
        "Base.Twice",
        "Base.Bad",
        "Base.Sound",
        "Base.Nothing",
        "Base.Old",
        "Base.Moveable",
        "Base.SmallBottle",
        "Base.Broken",
    ] {
        m.scripts.register(name, "item");
    }
    m.scripts.register("Base.Stir fry", "evolvedrecipe");
    assert_eq!(m.script_value("Base.Axe", "item", "MaxDamage", None).unwrap(), "2");
    assert_eq!(m.script_value("Base.Axe", "item", "Weight", None).unwrap(), "0");
    // The fake loader checks SwingAnim twice; the first comparison stores a string and returns.
    assert_eq!(m.script_value("Base.Axe", "item", "SwingAnim", None).unwrap(), r#""Bat""#);
    assert_eq!(m.script_value("Base.Axe", "item", "SwingSound", None).unwrap(), r#""123""#);
    assert_eq!(m.script_value("Other.Axe", "item", "MaxDamage", None).unwrap(), "9");
    assert_eq!(m.script_value("Base.Axe", "item", "component FluidContainer/Capacity", None).unwrap(), "13");
    assert_eq!(m.script_value("Base.Stir fry", "evolvedrecipe", "MaxItems", None).unwrap(), "4");
    assert_eq!(m.script_value("Base.Stir fry", "evolvedrecipe", "Cookable", None).unwrap(), "true");
    assert_eq!(
        m.script_value("Base.SmallBottle", "item", "component FluidContainer/Capacity", None).unwrap(),
        "0.05000000074505806"
    );
    let mut err = |script: &str, key: &str| format!("{:#}", m.script_value(script, "item", key, None).unwrap_err());
    assert!(err("Base.Bad", "MaxDamage").contains("Item.Load cannot split"));
    assert!(err("Base.Broken", "MaxDamage").contains("EvolvedRecipe"));
    assert!(err("Base.Old", "MaxDamage").contains("conditionally loaded"));
    assert!(err("Base.Moveable", "Weight").contains("world sprite"));
    for key in ["StaticModel", "MagazineType", "AimingMod"] {
        assert!(err("Base.Axe", key).contains("not a verified scalar"));
    }
    assert!(err("Base.Sound", "SoundMap").contains("scalar"));
    assert!(err("Base.Twice", "Weight").contains("defined in 2 places: a.txt (block 2), sub/b.txt (block 1)"));
    assert!(err("Base.Nothing", "A").contains("no item Base.Nothing"));
    assert!(err("Base.Axe", "component Missing/Max").contains("has no block component Missing"));
    assert!(err("Base.Axe", "MinDamage").contains("has no MinDamage"));
}

#[test]
fn adding_and_removing_an_inherited_hook_requires_acceptance() {
    use crate::facts::{Ended, Options, run};
    let (dir, _) = media(&[("scripts/one.txt", "module Base { item Axe { MaxDamage=2, SwingSound=Swing, } }")]);
    let game = dir.path();
    fake_game::facts_install(game, 0, None);
    let root = game.join("project");
    std::fs::create_dir_all(root.join("mod")).unwrap();
    let config = r#"[mod]
source="mod"
[facts]
module="Facts.lua"
fingerprints="hashes.txt"
[[facts.watch]]
code="zombie.scripting.entity.GameEntityScript.OnLoadedAfterLua"
note="explicit base implementation"
[[facts.value]]
name="value"
script="Base.Axe"
key="MaxDamage"
"#;
    std::fs::write(root.join("stagehand.toml"), config).unwrap();
    let facts = |accept| run(&Options { root: root.clone(), game: Some(game.to_owned()), check: false, accept });
    assert!(matches!(facts(true).unwrap(), Ended::Done(_)));
    fake_game::facts_install(game, 0, Some(("zombie/scripting/ScriptManager", "renumber")));
    assert!(matches!(
        run(&Options { root: root.clone(), game: Some(game.to_owned()), check: true, accept: false }).unwrap(),
        Ended::Done(_)
    ));
    for change in [Some(("zombie/scripting/objects/Item", "OnLoadedAfterLua")), None] {
        fake_game::facts_install(game, 0, change);
        let old = std::fs::read(root.join("hashes.txt")).unwrap();
        let Ended::Differs(reasons) = facts(false).unwrap() else {
            panic!("changing the override must stop the write")
        };
        assert!(reasons.iter().any(|r| r.contains("Item.<load-hooks>")), "{reasons:?}");
        assert_eq!(std::fs::read(root.join("hashes.txt")).unwrap(), old);
        assert!(matches!(facts(true).unwrap(), Ended::Done(_)));
        if change.is_some() {
            let file = root.join("stagehand.toml");
            std::fs::write(&file, config.replace("MaxDamage", "SwingSound")).unwrap();
            // The new hook calls a previously unused setter that clears swingSound.
            assert!(format!("{:#}", facts(false).unwrap_err()).contains("not a verified scalar"));
            std::fs::write(file, config).unwrap();
        }
    }
}

#[test]
fn translations_follow_the_games_routes_language_chain_and_format_tokens() {
    let (_dir, mut m) = media(&[
        (
            "lua/shared/Translate/EN/IG_UI.json",
            r#"{"IGUI_Fallback":"English","IGUI_Shared":"English","IGUI_Format":"%%1 %12 %1$s %9","IGUI_Break":"<br>100%%<BR><Br>","IGUI_Bad":"%q"}"#,
        ),
        ("lua/shared/Translate/FR/language.json", r#"{"language_name":"Français"}"#),
        ("lua/shared/Translate/FR/IG_UI.json", r#"{"IGUI_Fallback":"","IGUI_Shared":"Catégorie"}"#),
        ("lua/shared/Translate/CA/language.json", r#"{"language_name":"CA","base":"fr"}"#),
        ("lua/shared/Translate/CA/IG_UI.json", r#"{"IGUI_Shared":""}"#),
        ("lua/shared/Translate/EN/ItemName.json", r#"{"Base.Item":"An item<br> %% %1","IGUI_Fallback":"Wrong table"}"#),
        ("lua/shared/Translate/EN/Unknown.json", r#"{"IGUI_Ghost":"Ignored"}"#),
    ]);
    let (value, file) = m.translation("IGUI_Fallback", "FR", None).unwrap();
    assert_eq!((value.as_str(), file.as_str()), ("English", "EN/IG_UI.json"));
    let (value, file) = m.translation("IGUI_Shared", "ca", None).unwrap();
    assert_eq!((value.as_str(), file.as_str()), ("Catégorie", "FR/IG_UI.json"));
    assert_eq!(m.translation("IGUI_Format", "EN", None).unwrap().0, "%%1 %1$s2 %1$s$s %9$s");
    assert_eq!(m.translation("Base.Item", "EN", Some("ItemName")).unwrap().0, "An item<br> %% %1$s");
    assert_eq!(m.translation("IGUI_Break", "EN", None).unwrap().0, "\n100%\n<Br>");
    for (key, lang, file, why) in [
        ("IGUI_Bad", "EN", None, "unsupported Java format"),
        ("NoModule", "EN", Some("ItemName"), "requires a full item type"),
        ("Unrouted", "EN", Some("UI"), "no prefix routed"),
        ("IGUI_Ghost", "EN", None, "no translation IGUI_Ghost"),
        ("IGUI_Fallback", "EN", Some("ItemName"), "game reads IGUI_Fallback from IG_UI.json"),
        ("Base.Item", "EN", None, "no translation prefix"),
        ("Base.Item", "EN", Some("Unknown"), "does not load Unknown.json"),
        ("IGUI_Fallback", "..", None, "invalid translation language"),
    ] {
        assert!(m.translation(key, lang, file).unwrap_err().to_string().contains(why));
    }
}

#[test]
fn a_translation_table_with_duplicate_keys_is_refused() {
    let (_dir, mut m) = media(&[("lua/shared/Translate/EN/UI.json", r#"{"UI_Name":"one","UI_Name":"two"}"#)]);
    let err = m.translation("UI_Name", "EN", None).unwrap_err();
    assert!(format!("{err:#}").contains("duplicate key UI_Name"));
}

#[test]
fn text_from_a_file_is_the_lua_value_it_reads_as() {
    use crate::facts::typed;
    assert_eq!(typed("2.0", None).unwrap(), "2");
    assert_eq!(typed("-30.5", None).unwrap(), "-30.5");
    assert_eq!(typed("12", None).unwrap(), "12");
    assert_eq!(typed("true", None).unwrap(), "true");
    // Not a plain decimal, so a string unless it is said to be a number.
    assert_eq!(typed("1e5", None).unwrap(), "\"1e5\"");
    assert_eq!(typed("1e5", Some("number")).unwrap(), "100000");
    assert_eq!(typed(".5", None).unwrap(), "\".5\"");
    assert_eq!(typed("TRUE", None).unwrap(), "\"TRUE\"");
    assert_eq!(typed("TRUE", Some("boolean")).unwrap(), "true");
    assert_eq!(typed("12", Some("string")).unwrap(), "\"12\"");
    assert!(typed("inf", Some("number")).is_err());
    assert!(typed(&"9".repeat(400), None).is_err());
    assert_eq!(typed("9007199254740992", None).unwrap(), "9007199254740992");
    assert!(typed("9007199254740993", None).is_err());
    assert!(typed("9007199254740992.5", None).is_err());
    assert!(typed("yes", Some("boolean")).is_err());
    assert!(typed("1", Some("int")).unwrap_err().to_string().contains("give number, boolean or string"));
}

/// TSV columns: Module.Item, key, and the game's Lua-facing double or `refuse:reason` for a
/// known state-dependent value. A refusal of any numeric row is a coverage regression.
#[test]
fn item_fields_agree_with_the_game() {
    let install = std::env::var_os("PZ_GAME_DIR").map(PathBuf::from);
    let oracle = std::env::var_os("STAGEHAND_ITEM_ORACLE").map(PathBuf::from);
    let jar = match crate::lua::game_jar(install.as_deref()) {
        Ok(jar) => jar,
        Err(error) if install.is_none() && oracle.is_none() => {
            eprintln!("skipped installed-item regression: {error:#}");
            return;
        }
        Err(error) => panic!("installed-item regression requires the configured game: {error:#}"),
    };
    let corpus = match oracle {
        Some(path) => std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display())),
        None => include_str!("../../../tests/support/item-oracle.tsv").to_owned(),
    };
    let mut media = Media::beside(&jar);
    media.scripts.read_parameters(&mut crate::game_api::Loader::open(&jar).unwrap()).unwrap();
    let rows: Vec<_> = corpus
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (item, pair) = line.split_once('\t').unwrap();
            let (key, number) = pair.split_once('\t').unwrap();
            media.scripts.register(item, "item");
            (item, key, number)
        })
        .collect();
    assert!(!rows.is_empty(), "empty item oracle");
    let mut refused = 0;
    for &(item, key, expected) in &rows {
        let result = media.script_value(item, "item", key, None);
        if let Some(reason) = expected.strip_prefix("refuse:") {
            let error = match result {
                Err(error) => error,
                Ok(value) => panic!("{item}/{key} should refuse, got {value}"),
            };
            assert!(format!("{error:#}").contains(reason), "{item}/{key}: {error:#}");
            eprintln!("refusal\t{item}\t{key}\t{error:#}");
            refused += 1;
        } else {
            let literal = result.unwrap_or_else(|err| panic!("{item}/{key}: {err:#}"));
            assert_eq!(
                literal.parse::<f64>().unwrap().to_bits(),
                expected.parse::<f64>().unwrap().to_bits(),
                "{item}/{key}: Lua value {literal}, game value {expected}"
            );
        }
    }
    eprintln!(
        "{}/{} equal, {refused} expected refusals against {}",
        rows.len() - refused,
        rows.len(),
        crate::display_path(&jar)
    );
}
