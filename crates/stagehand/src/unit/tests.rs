use super::*;

#[test]
fn test_files_follow_the_globs_in_path_order_and_skip_the_labs_own_folders() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for file in [
        "tests/test_b.lua",
        "tests/test_a.lua",
        "tests/helper.lua",
        "tests/deep/more/test_c.lua",
        ".lab/run/tests/test_x.lua",
        "target/tests/test_y.lua",
        "other/test_z.lua",
        ".claude/worktrees/copy/tests/test_w.lua",
    ] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let found = test_files(root, &["tests/test_*.lua".into(), "tests/**/test_*.lua".into()]).unwrap();
    let names: Vec<String> =
        found.iter().map(|f| f.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/")).collect();
    assert_eq!(names, ["tests/deep/more/test_c.lua", "tests/test_a.lua", "tests/test_b.lua"]);
    // A glob with no wildcard names its one file.
    let one = test_files(root, &["tests/test_b.lua".into()]).unwrap();
    assert_eq!(one, [root.join("tests/test_b.lua")]);
}

fn end(status: &str, error: &str) -> FileEnd {
    FileEnd { status: status.into(), ms: 5, instructions: 10, error: error.into() }
}

fn printed(lines: &[&str], patterns: &Patterns) -> Printed {
    let mut p = Printed::default();
    for line in lines {
        p.add(line, patterns);
    }
    p
}

#[test]
fn a_file_is_judged_by_how_it_ended_and_then_by_its_output() {
    let none = Patterns { pass: None, fail: Vec::new() };
    let lines = ["ok 1", "", "2 cases passed", " "];
    let plain = printed(&lines, &none);
    assert_eq!(judge_file(Some(&end("ok", "")), &plain, &none, 9), (Status::Passed, "2 cases passed".into()));
    assert_eq!(judge_file(None, &plain, &none, 9).0, Status::Failed);
    assert_eq!(
        judge_file(Some(&end("error", "\ntest.lua:3: boom\nstack")), &plain, &none, 9),
        (Status::Failed, "raised: test.lua:3: boom".into())
    );
    assert_eq!(
        judge_file(Some(&end("timeout", "")), &plain, &none, 9),
        (Status::Failed, "still running after 9 s".into())
    );
    let strict =
        Patterns { pass: Some(Regex::new("^\\d+ cases passed$").unwrap()), fail: vec![Regex::new("^not ok").unwrap()] };
    assert_eq!(judge_file(Some(&end("ok", "")), &printed(&lines, &strict), &strict, 9).0, Status::Passed);
    let failing = printed(&["not ok 2 - adds", "not ok 3", "2 cases passed"], &strict);
    assert_eq!(
        judge_file(Some(&end("ok", "")), &failing, &strict, 9),
        (Status::Failed, "fail pattern: not ok 2 - adds".into())
    );
    assert!(judge_file(Some(&end("ok", "")), &printed(&["ok"], &strict), &strict, 9).1.starts_with("no line matched"));
}

#[test]
fn the_childs_lines_are_read_back_by_file_and_only_the_lab_speaks_the_protocol() {
    let mut c = Collected::new(Patterns { pass: None, fail: vec![Regex::new("^not ok").unwrap()] });
    assert_eq!(c.take("lab\tSTAGEHAND-ENVIRONMENT\tkahlua2: upstream"), Event::Environment);
    assert_eq!(c.take("0\tSTAGEHAND-FILE\t0\tok\t1\t2\t"), Event::Line(0, "STAGEHAND-FILE\t0\tok\t1\t2\t"));
    assert_eq!(c.take("other\tSTAGEHAND-FILE\t0\tok\t1\t2\t"), Event::Other, "only the lab ends a file");
    assert_eq!(c.take("1\tnot ok 4"), Event::Line(1, "not ok 4"));
    assert_eq!(c.take("lab\tSTAGEHAND-FILE\t1\terror\t12\t340\tt.lua:1: x%0Astack"), Event::End(1));
    assert_eq!(c.take("lab\tSTAGEHAND-FILE\t2\tok\tbad\t1\t"), Event::Other);
    assert_eq!(c.environment.as_deref(), Some("kahlua2: upstream"));
    assert_eq!(c.printed[&1].fail_line.as_deref(), Some("not ok 4"));
    assert_eq!(
        c.ends[&1],
        FileEnd { status: "error".into(), ms: 12, instructions: 340, error: "t.lua:1: x\nstack".into() }
    );
    assert!(!c.ends.contains_key(&0) && !c.ends.contains_key(&2));
    assert_eq!(c.malformed.len(), 1, "{:?}", c.malformed);
}
