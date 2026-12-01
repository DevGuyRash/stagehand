use super::*;
use crate::fake_game;

fn loader(build: u8) -> (tempfile::TempDir, Loader) {
    let dir = tempfile::tempdir().unwrap();
    fake_game::rules_install(dir.path(), build);
    let loader = Loader::open(&dir.path().join("projectzomboid.jar")).unwrap();
    (dir, loader)
}

#[test]
fn a_method_renders_as_its_instructions_with_their_operands_resolved() {
    let (_dir, mut loader) = loader(0);
    let class = loader.class("zombie/Rules").unwrap();
    let rendered = |name: &str, descriptor: &str| {
        let m = class.methods.iter().find(|m| m.name == name && m.descriptor == descriptor).unwrap();
        render(&class, m).unwrap()
    };
    // Written out from the fake's code (tests/support/fake_game.rs). 1.5f is 0x3fc00000, and its `ldc` is shown as
    // `ldc_w` (13); steady's ifeq at pc 4 jumps to pc 8, its fifth instruction.
    assert_eq!(rendered("formula", "()V"), "formula()V 0009\n05\n10 40\n13 f:3fc00000\n11 1000\nb1\n");
    assert_eq!(rendered("steady", "()V"), "steady()V 0001\n2a\nb6 zombie/inventory/Item.getType:()V\n99 @4\nb1\nb1\n");
    // dispatch's instructions start at pcs 0, 1, 24, 25, 44, 50, 55, 56, 57, 60, 61 and 62, so pc 24 is instruction 2,
    // 44 is 4, 55 is 6, 60 is 9 and 61 is 10; goto_w is shown as goto (a7).
    assert_eq!(
        rendered("dispatch", "(I)V"),
        "dispatch(I)V 0009\n1a\naa default @2 0..1 @2 @9\n1a\nab default @4 7:@9\nc4 84 0 300\na7 @6\n00\n1a\n9a @6\nb1\n57\nb1\n\
         try @6..@9 @10 c:java/lang/RuntimeException\ntry @6..@9 @10 any\n"
    );
    // Each call site by its bootstrap's handle and arguments; the lambda's synthetic body (private static synthetic:
    // 100a) inlined, numbered rather than named.
    assert_eq!(
        rendered("named", "()V"),
        "named()V 0009\n\
         ba dyn:applyAsInt:()Ljava/util/function/IntUnaryOperator; mh:6:java/lang/invoke/LambdaMetafactory.metafactory:()V\
         [mt:(I)I, mh:6:<synthetic #0>:(I)I 100a {1a; 05; 68; ac}, mt:(I)I]\n\
         57\n10 5\n\
         ba dyn:makeConcatWithConstants:(I)Ljava/lang/String; \
         mh:6:java/lang/invoke/StringConcatFactory.makeConcatWithConstants:()V[s:\"old=\\u{1}\"]\n\
         57\nb1\n"
    );
}

#[test]
fn an_enum_switchs_table_is_the_code_that_fills_it() {
    let (_dir, mut loader) = loader(0);
    let class = loader.class("zombie/Rules").unwrap();
    let choose = class.methods.iter().find(|m| m.name == "choose").unwrap();
    // The table's class's static initializer (fake_game::rules_map_class), inlined and numbered; its own name inside
    // it as <switchmap>. newarray's int is type 10.
    assert_eq!(
        render_in(&class, choose, Some(&mut loader)).unwrap(),
        "choose(Lzombie/Kind;)V 0009\n\
         b2 <switchmap #0>.$SwitchMap$zombie$Kind {b8 zombie/Kind.values:()[Lzombie/Kind;; be; bc 10; \
         b3 <switchmap>.$SwitchMap$zombie$Kind:[I; b2 <switchmap>.$SwitchMap$zombie$Kind:[I; \
         b2 zombie/Kind.RUN:Lzombie/Kind;; b6 zombie/Kind.ordinal:()I; 04; 4f; b1}\n\
         2a\nb6 zombie/Kind.ordinal:()I\n2e\n57\nb1\n"
    );
    // Without the game's classes at hand, the table is the field it is.
    assert!(render(&class, choose).unwrap().contains("b2 zombie/Rules$1.$SwitchMap$zombie$Kind:[I\n"));
}

#[test]
fn a_fingerprint_holds_across_a_rebuild_and_changes_with_what_the_code_does() {
    let watched = ["formula", "steady", "dispatch", "named", "choose", "*"];
    let prints = |build: u8| -> Vec<String> {
        let (_dir, mut loader) = loader(build);
        watched.iter().map(|m| fingerprint(&mut loader, &format!("zombie.Rules.{m}")).unwrap().unwrap()).collect()
    };
    let base = prints(0);
    // Each build's one change (fake_game::rules_class), and the watched code it is in: the whole class holds them all.
    // A lambda named anew (build 9), or a switch table's class (build 11), is no change to what any code does.
    let expected: [(u8, &[&str]); 11] = [
        (1, &[]),
        (2, &["formula", "*"]),
        (3, &["named", "*"]),
        (4, &["named", "*"]),
        (5, &["dispatch", "*"]),
        (6, &["dispatch", "*"]),
        (7, &["steady", "*"]),
        (8, &["steady", "*"]),
        (9, &[]),
        (10, &["choose", "*"]),
        (11, &[]),
    ];
    for (build, changed) in expected {
        let now = prints(build);
        let found: Vec<&str> =
            watched.iter().zip(base.iter().zip(&now)).filter(|(_, (a, b))| a != b).map(|(w, _)| *w).collect();
        assert_eq!(found, changed, "build {build}");
    }
    assert!(base.iter().all(|p| p.len() == 12));
    let (_dir, mut built) = loader(0);
    assert_eq!(fingerprint(&mut built, "zombie.Rules.nothing").unwrap(), None);
    assert_eq!(fingerprint(&mut built, "zombie.Gone.x").unwrap(), None);
}

#[test]
fn values_are_read_from_a_fields_constant_or_a_methods_literals() {
    let (_dir, mut loader) = loader(0);
    let field = |loader: &mut Loader, name: &str| field_value(loader, &format!("zombie.Rules.{name}"));
    assert_eq!(field(&mut loader, "REACH").unwrap(), "0.7200000286102295");
    assert_eq!(field(&mut loader, "COUNT").unwrap(), "3");
    assert_eq!(field(&mut loader, "BIG").unwrap(), "5000000000");
    assert_eq!(field(&mut loader, "RATIO").unwrap(), "0.25");
    assert_eq!(field(&mut loader, "LABEL").unwrap(), "\"bite\"");
    assert_eq!(field(&mut loader, "ON").unwrap(), "true", "a boolean field's 1");
    // a"b\<tab>c<U+0001>d, in Lua 5.1's escapes.
    assert_eq!(field(&mut loader, "QUOTE").unwrap(), r#""a\"b\\\tc\001d""#);
    assert_eq!(field(&mut loader, "NEG_ZERO").unwrap(), "-1 / math.huge");
    assert!(
        format!("{:#}", field(&mut loader, "HUGE").unwrap_err()).contains("beyond what a Lua number holds exactly")
    );
    assert!(field(&mut loader, "SET").unwrap_err().to_string().contains("no compile-time constant"));
    let literal = |loader: &mut Loader, n| literal_value(loader, "zombie.Rules.formula", n);
    let all: Vec<String> = (0..5).map(|n| literal(&mut loader, n).unwrap()).collect();
    assert_eq!(all, ["2", "40", "1.5", "1000", "-1"]);
    assert!(literal(&mut loader, 5).unwrap_err().to_string().contains("has 5 numeric literals, so none is 5"));
    assert_eq!(literal_value(&mut loader, "zombie.Rules.named", 0).unwrap(), "5");
    assert!(literal_value(&mut loader, "zombie.Rules.dispatch", 0).unwrap_err().to_string().contains("has 0 numeric"));
}

#[test]
fn numbers_and_strings_are_written_as_lua_5_1_reads_them_back() {
    assert_eq!(lua_number(f64::NAN), "0 / 0");
    assert_eq!(lua_number(f64::INFINITY), "math.huge");
    assert_eq!(lua_number(f64::NEG_INFINITY), "-math.huge");
    assert_eq!(lua_number(0.0), "0");
    assert_eq!(lua_number(-0.0), "-1 / math.huge");
    // A NUL before digits keeps all three of its own, so the digits stay characters.
    assert_eq!(lua_string("\u{0}12\r\n\u{7f}"), r#""\00012\r\n\127""#);
    assert_eq!(lua_string("café"), r#""caf\195\169""#);
    // A string constant in a fingerprint, the same whatever the toolchain's own Unicode tables say.
    for (text, expected) in [
        (JavaText::Unicode("caf\u{e9}\u{1}\"\\".into()), r#""caf\u{e9}\u{1}\"\\""#),
        (JavaText::Unpaired(".utf16:d800".into()), ".utf16:d800"),
        (JavaText::Unicode(".utf16:d800".into()), r#"".utf16:d800""#),
        (JavaText::Unicode("\u{fffd}".into()), r#""\u{fffd}""#),
    ] {
        let mut rendered = String::new();
        stable_text(&text, &mut rendered).unwrap();
        assert_eq!(rendered, expected);
    }
}

#[test]
fn the_module_nests_values_by_their_names() {
    let value = |name: &str, literal: &str, source: &str| (name.to_string(), literal.to_string(), source.to_string());
    let values = [
        value("bite.reach", "0.72", "a.B.REACH"),
        value("bite.label", "\"bite\"", "a.B.LABEL"),
        value("count", "3", "a.B.COUNT"),
        value("odd-name.x", "1", "a.B.formula, literal 0"),
        value("door.break", "2", "a.B.BREAK"),
        value("say \"hi\"", "4", "a.B.HI"),
    ];
    let text = module_text(&values).unwrap();
    let body = text.lines().skip(2).collect::<Vec<_>>().join("\n");
    assert_eq!(
        body,
        "return {\n    bite = {\n        label = \"bite\", -- a.B.LABEL\n        reach = 0.72, -- a.B.REACH\n    },\n    count = 3, -- a.B.COUNT\n    door = {\n        [\"break\"] = 2, -- a.B.BREAK\n    },\n    [\"odd-name\"] = {\n        x = 1, -- a.B.formula, literal 0\n    },\n    [\"say \\\"hi\\\"\"] = 4, -- a.B.HI\n}"
    );
    assert!(text.starts_with("-- Generated by `stagehand facts`"));
    for clash in [
        vec![value("bite", "1", "s"), value("bite.reach", "2", "s")],
        vec![value("bite.reach", "2", "s"), value("bite", "1", "s")],
        vec![value("count", "1", "s"), value("count", "2", "s")],
        vec![value("a..b", "1", "s")],
    ] {
        assert!(module_text(&clash).is_err(), "{clash:?}");
    }
}

fn push(pool: &mut Vec<Constant>, c: Constant) -> u16 {
    pool.push(c);
    (pool.len() - 1) as u16
}

/// A `Code` attribute holding `code`, with no handlers.
fn code_attr(code: &[u8]) -> (String, Vec<u8>) {
    let mut bytes = vec![0, 2, 0, 2];
    bytes.extend((code.len() as u32).to_be_bytes());
    bytes.extend(code);
    bytes.extend([0, 0, 0, 0]);
    ("Code".to_string(), bytes)
}

fn method(access: u16, name: &str, code: &[u8]) -> Member {
    Member { access, name: name.into(), descriptor: "()V".into(), attributes: vec![code_attr(code)] }
}

fn class(pool: Vec<Constant>, methods: Vec<Member>, bootstrap: Vec<(u16, Vec<u16>)>) -> ClassFile {
    ClassFile {
        pool,
        access: 0,
        name: "a/B".into(),
        super_class: None,
        interfaces: Vec::new(),
        visible_annotations: Vec::new(),
        fields: Vec::new(),
        methods,
        bootstrap,
    }
}

#[test]
fn malformed_constants_end_rather_than_recur() {
    // A handle naming itself, and a dynamic constant whose bootstrap's handle and argument are that constant again.
    let c = class(
        vec![
            Constant::Other,
            Constant::MethodHandle(6, 1),
            Constant::Dynamic(0, 3),
            Constant::NameAndType(4, 4),
            Constant::Utf8(JavaText::Unicode("x".into())),
        ],
        Vec::new(),
        vec![(2, vec![2])],
    );
    assert_eq!(Renderer::new(&c, None).reference(1).unwrap(), "mh:6:?");
    // The bootstrap's handle is the dynamic constant itself, not a method handle: a broken class, refused.
    assert!(Renderer::new(&c, None).reference(2).unwrap_err().to_string().contains("not a method handle"));
    // A call site that is its own bootstrap's argument.
    let c = class(
        vec![
            Constant::Other,
            Constant::InvokeDynamic(0, 3),
            Constant::MethodHandle(6, 0),
            Constant::NameAndType(4, 4),
            Constant::Utf8(JavaText::Unicode("x".into())),
        ],
        Vec::new(),
        vec![(2, vec![1])],
    );
    assert!(Renderer::new(&c, None).reference(1).unwrap_err().to_string().contains("not a loadable constant"));
    // A handler inside an instruction (pc 1 of a bipush).
    let mut code = code_attr(&[0x10, 5, 0x57, 0xb1]);
    code.1.truncate(code.1.len() - 4);
    code.1.extend([0, 1, 0, 1, 0, 3, 0, 3, 0, 0, 0, 0]);
    let broken = Member { access: 9, name: "m".into(), descriptor: "()V".into(), attributes: vec![code] };
    assert!(render(&c, &broken).unwrap_err().to_string().contains("inside an instruction"));
}

/// `a/B` with `outer`, which makes a lambda that makes a lambda, ten deep; the innermost loads `innermost` (an
/// `iconst`), and the fifth's code is `fifth`.
fn nested(innermost: u8, fifth: Option<&[u8]>) -> ClassFile {
    let mut pool = vec![Constant::Other];
    let this_name = push(&mut pool, Constant::Utf8(JavaText::Unicode("a/B".into())));
    let this = push(&mut pool, Constant::Class(this_name));
    let void = push(&mut pool, Constant::Utf8(JavaText::Unicode("()V".into())));
    let factory_name = push(&mut pool, Constant::Utf8(JavaText::Unicode("factory".into())));
    let factory_nat = push(&mut pool, Constant::NameAndType(factory_name, void));
    let factory = push(&mut pool, Constant::Method(this, factory_nat));
    let factory = push(&mut pool, Constant::MethodHandle(6, factory));
    let run_name = push(&mut pool, Constant::Utf8(JavaText::Unicode("run".into())));
    let run = push(&mut pool, Constant::NameAndType(run_name, void));
    let handles: Vec<u16> = (0..10)
        .map(|i| {
            let name = push(&mut pool, Constant::Utf8(JavaText::Unicode(format!("lambda$x${i}").into_boxed_str())));
            let nat = push(&mut pool, Constant::NameAndType(name, void));
            let m = push(&mut pool, Constant::Method(this, nat));
            push(&mut pool, Constant::MethodHandle(6, m))
        })
        .collect();
    let mut bootstrap = Vec::new();
    let mut make = |pool: &mut Vec<Constant>, lambda: u16| -> Vec<u8> {
        bootstrap.push((factory, vec![lambda]));
        let site = push(pool, Constant::InvokeDynamic((bootstrap.len() - 1) as u16, run));
        let [hi, lo] = site.to_be_bytes();
        vec![0xba, hi, lo, 0, 0, 0x57, 0xb1]
    };
    let mut methods = vec![method(0x0009, "outer", &make(&mut pool, handles[0]))];
    for i in 0..10 {
        let code = match i {
            9 => vec![innermost, 0x57, 0xb1],
            4 if fifth.is_some() => fifth.unwrap().to_vec(),
            _ => make(&mut pool, handles[i + 1]),
        };
        methods.push(method(0x100a, &format!("lambda$x${i}"), &code));
    }
    class(pool, methods, bootstrap)
}

#[test]
fn a_lambda_any_depth_down_is_part_of_the_code_that_makes_it() {
    let outer = |c: &ClassFile| render(c, c.methods.iter().find(|m| m.name == "outer").unwrap());
    let (two, three) = (outer(&nested(0x05, None)).unwrap(), outer(&nested(0x06, None)).unwrap());
    assert_ne!(two, three, "the innermost lambda's iconst_2 against its iconst_3");
    assert!(two.contains("<synthetic #9>") && !two.contains("..."), "{two}");
    // A lambda body that cannot be read fails the fingerprint rather than hashing as text.
    let err = outer(&nested(0x05, Some(&[0x10]))).unwrap_err();
    assert!(format!("{err:#}").contains("lambda$x$4, inlined"), "{err:#}");
}

#[test]
fn two_loads_of_one_dynamic_constant_read_apart_from_loads_of_two_equal_ones() {
    let mut pool = vec![Constant::Other];
    let x = push(&mut pool, Constant::Utf8(JavaText::Unicode("x".into())));
    let nat = push(&mut pool, Constant::NameAndType(x, x));
    let one = push(&mut pool, Constant::Dynamic(0, nat));
    let other = push(&mut pool, Constant::Dynamic(0, nat));
    let handle = push(&mut pool, Constant::MethodHandle(6, 0));
    let c = class(
        pool,
        vec![
            method(9, "same", &[0x12, one as u8, 0x12, one as u8, 0xb1]),
            method(9, "equal", &[0x12, one as u8, 0x12, other as u8, 0xb1]),
        ],
        vec![(handle, Vec::new())],
    );
    let (same, equal) = (render(&c, &c.methods[0]).unwrap(), render(&c, &c.methods[1]).unwrap());
    assert_eq!(same, "same()V 0009\n13 cd#0:x:x mh:6:?[]\n13 cd#0\nb1\n");
    assert_eq!(equal, "equal()V 0009\n13 cd#0:x:x mh:6:?[]\n13 cd#1:x:x mh:6:?[]\nb1\n");
}
