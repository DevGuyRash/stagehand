use super::{Lab, text};
use serde_json::{Value, json};
use std::fs;

fn run(lab: &Lab, name: &str, rows: &[(i32, i32)]) {
    fs::create_dir_all(lab.path(name)).unwrap();
    let rows = rows
        .iter()
        .map(|&(ms, ok)| json!({"kind":"cycle","source":"client0","ms":ms,"ok":ok}).to_string() + "\n")
        .collect::<String>();
    fs::write(lab.path(name).join("events.jsonl"), rows).unwrap();
}

fn events(lab: &Lab, name: &str, lines: &[&str]) {
    fs::create_dir_all(lab.path(name)).unwrap();
    fs::write(lab.path(name).join("events.jsonl"), lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
}

const CONFIG: &str = r#"
[mod]
source = "model"
[unit]
environment = "kahlua2"
roots = ["model"]
tests = ["check.lua"]
[calibrate]
module = "model/Measured.lua"
runs = ["a","b"]
[calibrate.measure.time]
event = "cycle"
source = "client0"
field = "ms"
min = 0
[calibrate.measure.success]
event = "cycle"
field = "ok"
compare = "mean"
"#;

fn project() -> Lab {
    let lab = Lab::quick(20.0);
    fs::write(lab.path("stagehand.toml"), CONFIG).unwrap();
    run(&lab, "a", &[(10, 0), (14, 1), (-1, 0)]);
    run(&lab, "b", &[(12, 1), (16, 1)]);
    lab
}

fn rows(out: &std::process::Output) -> Vec<Value> {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}{}", text(&out.stdout), text(&out.stderr)))
}

fn close(v: &Value, want: f64) -> bool {
    v.as_f64().is_some_and(|x| (x - want).abs() <= want.abs() * 1e-10)
}

#[test]
fn measured_module_loads_in_the_model_and_check_binds_every_byte_of_the_runs() {
    let lab = project();
    let module = lab.path("model/Measured.lua");
    assert!(!lab.run(&["calibrate", "--check"]).status.success());
    assert!(!module.exists());
    let out = lab.run(&["calibrate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // a's -1 is under the limit of 0: 10, 14, 12 and 16 count. Every ok counts: 0, 1, 0, 1, 1.
    let said = text(&out.stderr);
    assert!(said.contains("time: 4 readings from 2 runs, 1 set aside (ms under 0: 1)"), "{said}");
    assert!(said.contains("success: 5 readings from 2 runs, 0 set aside"), "{said}");
    let original = fs::read(&module).unwrap();
    fs::write(
        lab.path("check.lua"),
        r#"
local M = require("Measured")
local t = M.measurements.time
assert(t.n == 4 and t.runs == 2 and t.min == 10 and t.max == 16 and t.mean == 13 and t.median == 13)
assert(t.aside == 1 and t.reasons["ms under 0"] == 1)
local e = t.examples[1]
assert(e.run == "a" and e.at == "events.jsonl:3" and e.value == -1 and e.reason == "ms under 0" and t.examples[2] == nil)
local s = M.measurements.success
assert(s.n == 5 and s.runs == 2 and s.mean == 3 / 5 and s.median == 1 and s.aside == 0)
for reason in pairs(s.reasons) do error("set aside: " .. reason) end
assert(#M.runs.a == 64 and #M.runs.b == 64)
"#,
    )
    .unwrap();
    let out = lab.run(&["unit", "--evidence", "unit-evidence"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(lab.run(&["calibrate", "--check"]).status.success());
    // An event no measurement reads leaves every value as it was, and still changes the run.
    let path = lab.path("a/events.jsonl");
    let mut trace = fs::read_to_string(&path).unwrap();
    trace.push_str("{\"source\":\"server\",\"kind\":\"noise\",\"x\":1}\n");
    fs::write(&path, trace).unwrap();
    let stale = lab.run(&["calibrate", "--check"]);
    assert!(!stale.status.success() && text(&stale.stderr).contains("differs from source runs"));
    assert_eq!(fs::read(&module).unwrap(), original);
    fs::write(path, "{bad\n").unwrap();
    let bad = lab.run(&["calibrate"]);
    assert!(!bad.status.success() && text(&bad.stderr).contains("events.jsonl:1"));
    assert_eq!(fs::read(&module).unwrap(), original);
}

fn ten_and_ten(lab: &Lab) -> String {
    // Two runs of ten cycles: 100 to 109 ms and 110 to 119 ms, every other one a success. The limit of 150 sets
    // nothing of theirs aside.
    let config =
        CONFIG.replace("runs = [\"a\",\"b\"]", "runs = [\"c\",\"d\"]").replace("min = 0", "min = 0\nmax = 150");
    fs::write(lab.path("stagehand.toml"), &config).unwrap();
    run(lab, "c", &(0..10).map(|i| (100 + i, i % 2)).collect::<Vec<_>>());
    run(lab, "d", &(0..10).map(|i| (110 + i, i % 2)).collect::<Vec<_>>());
    let out = lab.run(&["calibrate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    config
}

#[test]
fn conform_says_outside_only_where_chance_does_not_explain_it() {
    let lab = project();
    ten_and_ten(&lab);
    // A held-out run makes three tests: the times' readings and what they set aside (the times have limits), and
    // the successes' readings. Each is held to 1% / 3.
    // Four readings at 130 to 133 ms, all beyond the twenty training readings: of the C(24, 4) = 10626 orders of
    // the 24, 5 put all four beyond. Successes, 2 of 4 against 10 of 20, part nothing; and no four readings could
    // have shown a rate apart by chance under 1% / 3 (the furthest, all four 1 or all four 0, come by chance
    // (C(14, 4) + C(10, 4)) / C(24, 4) = 1211 / 10626), so the rate is undecided.
    run(&lab, "far", &[(130, 1), (131, 0), (132, 1), (133, 0)]);
    let out = lab.run(&["conform", "--holdout", "far"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let r = rows(&out);
    assert_eq!(
        (r[0]["kind"].clone(), r[0]["verdict"].clone(), r[0]["chance"].clone()),
        (json!("success"), json!("undecided"), json!(1.0))
    );
    assert_eq!(
        (r[1]["kind"].clone(), r[1]["verdict"].clone(), r[1]["beyond"].clone()),
        (json!("time"), json!("outside"), json!(4))
    );
    assert!(close(&r[1]["chance"], 5.0 / 10626.0), "{}", r[1]);
    assert_eq!(
        (r[1]["aside_chance"].clone(), r[1]["under"].clone(), r[1]["over"].clone()),
        (json!(1.0), json!(0.0), json!(14.0))
    );
    assert_eq!((r[1]["trained_on"].clone(), r[1]["prediction"].clone()), (json!(20), json!({"min":100.0,"max":119.0})));
    assert!(text(&out.stderr).contains("0 consistent, 1 outside, 1 undecided, 0 without a prediction, 0 not observed"));

    // One reading of four just beyond is what a run of the same game does with chance 1 - (20 * 19) / (24 * 23).
    run(&lab, "near", &[(120, 1), (105, 0), (101, 1), (118, 0)]);
    let out = lab.run(&["conform", "--holdout", "near"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let r = rows(&out);
    assert_eq!(
        (r[1]["verdict"].clone(), r[1]["beyond"].clone(), r[1]["over"].clone()),
        (json!("consistent"), json!(1), json!(1.0))
    );
    assert!(close(&r[1]["chance"], 1.0 - 380.0 / 552.0), "{}", r[1]);

    // Readings over the limit are set aside, and a run that sets aside all four of its readings, where the training
    // runs set aside none of twenty, does so by chance 1 / C(24, 4).
    run(&lab, "slow", &[(200, 1), (210, 0), (220, 1), (230, 0)]);
    let out = lab.run(&["conform", "--holdout", "slow"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let r = rows(&out);
    assert_eq!(
        (r[1]["verdict"].clone(), r[1]["n"].clone(), r[1]["aside"].clone(), r[1]["chance"].clone()),
        (json!("outside"), json!(0), json!(4), Value::Null)
    );
    assert!(close(&r[1]["aside_chance"], 1.0 / 10626.0), "{}", r[1]);

    // Twenty successes of twenty against ten of twenty: dealt at random, the forty readings (thirty successes, ten
    // failures) part as far only when the twenty dealt to one side are all successes or hold all ten failures,
    // 2 C(30, 10) of C(40, 20) deals, counted exactly.
    run(&lab, "rate", &(0..20).map(|i| (100 + i, 1)).collect::<Vec<_>>());
    let out = lab.run(&["conform", "--holdout", "rate"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let r = rows(&out);
    assert_eq!((r[0]["verdict"].clone(), r[0]["observation"]["min"].clone()), (json!("outside"), json!(1.0)));
    assert!(close(&r[0]["chance"], 2.0 * 30045015.0 / 137846528820.0), "{}", r[0]);
    assert_eq!((r[1]["verdict"].clone(), r[1]["chance"].clone()), (json!("consistent"), json!(1.0)));

    // Each run held out from the other, six tests sharing 1%: c's ten readings all lie under d's ten (11 orders of
    // C(20, 10) = 184756). Ten successes could not have parted from the other run's five of ten by chance under
    // 1% / 6 (all ten 0 or all ten 1 come by chance 2 C(15, 5) / C(20, 10) = 6006 / 184756), so the rate is
    // undecided.
    let out = lab.run(&["conform"]);
    assert_eq!(out.status.code(), Some(1));
    let r = rows(&out);
    assert_eq!(r.len(), 4);
    for (row, held) in [(1, "c"), (3, "d")] {
        assert_eq!((r[row]["holdout"].clone(), r[row]["verdict"].clone()), (json!(held), json!("outside")));
        assert!(close(&r[row]["chance"], 11.0 / 184756.0), "{}", r[row]);
    }
    assert_eq!((r[0]["verdict"].clone(), r[2]["verdict"].clone()), (json!("undecided"), json!("undecided")));

    fs::copy(lab.path("c/events.jsonl"), lab.path("far/events.jsonl")).unwrap();
    let duplicate = lab.run(&["conform", "--holdout", "far"]);
    assert!(!duplicate.status.success() && text(&duplicate.stderr).contains("duplicate"));
}

#[test]
fn a_rate_that_never_varies_is_judged_like_any_other() {
    let lab = project();
    let config = CONFIG.replace("runs = [\"a\",\"b\"]", "runs = [\"e\",\"f\"]");
    fs::write(lab.path("stagehand.toml"), config).unwrap();
    // Twenty cycles a run, every one a success, the times 100 to 119 ms in an order of each run's own (the same
    // trace twice would be refused as one run).
    for (name, step) in [("e", 1), ("f", 3), ("fresh", 7)] {
        run(&lab, name, &(0..20).map(|i| (100 + i * step % 20, 1)).collect::<Vec<_>>());
    }
    assert!(lab.run(&["calibrate"]).status.success());
    let out = lab.run(&["conform", "--holdout", "fresh"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let r = rows(&out);
    // Twenty of 1 against forty of 1 part nothing; twenty of 0 would have parted as far only in the one deal of
    // C(60, 20) that gives one side all twenty 0s, far under 1% / 3.
    assert_eq!(
        (r[0]["kind"].clone(), r[0]["verdict"].clone(), r[0]["chance"].clone()),
        (json!("success"), json!("consistent"), json!(1.0))
    );
    // The same times as both training runs, within their range.
    assert_eq!((r[1]["verdict"].clone(), r[1]["beyond"].clone()), (json!("consistent"), json!(0)));
}

#[test]
fn fixture_outcomes_are_rates_and_a_kind_a_run_never_showed_does_not_fail_it() {
    use stagehand::session::events::{EventLog, fields};
    let lab = project();
    // b's cycles as the fixture writes them: `EV cycle ms=12 ok=true` becomes the text "true" in the log.
    fs::remove_file(lab.path("b/events.jsonl")).unwrap();
    let log = EventLog::create(&lab.path("b/events.jsonl")).unwrap();
    for line in ["ms=12 ok=true", "ms=16 ok=true"] {
        log.emit("client0", "cycle", Value::Object(fields(line)));
    }
    log.emit("client1", "cycle", Value::Object(fields("ms=13 ok=yes")));
    drop(log);
    let out = lab.run(&["calibrate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let module = fs::read_to_string(lab.path("model/Measured.lua")).unwrap();
    // a gives ok 0, 1, 0 and b gives true, true: five readings, three of them 1. client1's "yes" is no number.
    assert!(
        module.contains(r#"["success"] = { n = 5, runs = 2, min = 0, median = 1, max = 1, mean = 0.6, aside = 1,"#),
        "{module}"
    );
    assert!(module.contains(r#"["ok is neither a number nor a boolean"] = 1"#), "{module}");

    // A run whose cycles carry no outcome shows no rate: nothing the model foretold was wrong. Its times lie within
    // the twenty training readings, and four of them could have shown otherwise.
    ten_and_ten(&lab);
    events(
        &lab,
        "quiet",
        &[105, 112, 101, 118]
            .map(|ms| format!(r#"{{"kind":"cycle","source":"client0","ms":{ms}}}"#))
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let out = lab.run(&["conform", "--holdout", "quiet"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let r = rows(&out);
    assert_eq!((r[0]["kind"].clone(), r[0]["verdict"].clone()), (json!("success"), json!("no_observation")));
    assert_eq!((r[0]["unreadable"].clone(), r[0]["under"].clone()), (json!(4), Value::Null));
    assert_eq!((r[1]["kind"].clone(), r[1]["verdict"].clone()), (json!("time"), json!("consistent")));
    assert!(text(&out.stderr).contains("1 consistent, 0 outside, 0 undecided, 0 without a prediction, 1 not observed"));

    // A run that showed nothing at all decided nothing, which is not a pass.
    events(&lab, "silent", &[r#"{"kind":"beat","source":"client0","fps":30}"#]);
    let out = lab.run(&["conform", "--holdout", "silent"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("no row could be decided"));
}

#[test]
fn runs_must_be_the_projects_own_and_conform_judges_only_a_current_module() {
    let lab = project();
    let outside = lab.path("a").canonicalize().unwrap();
    let absolute =
        CONFIG.replace("runs = [\"a\",\"b\"]", &format!("runs = [{:?},\"b\"]", outside.display().to_string()));
    fs::write(lab.path("stagehand.toml"), absolute).unwrap();
    let out = lab.run(&["calibrate"]);
    assert!(!out.status.success() && text(&out.stderr).contains("inside the project"), "{}", text(&out.stderr));
    fs::write(lab.path("stagehand.toml"), CONFIG.replace("runs = [\"a\",\"b\"]", "runs = [\"../a\",\"b\"]")).unwrap();
    assert!(!lab.run(&["calibrate"]).status.success());

    fs::write(lab.path("stagehand.toml"), CONFIG).unwrap();
    let missing = lab.run(&["conform"]);
    assert!(!missing.status.success() && text(&missing.stderr).contains("run stagehand calibrate first"));
    assert!(lab.run(&["calibrate"]).status.success());
    run(&lab, "b", &[(12, 1), (17, 1)]);
    let stale = lab.run(&["conform"]);
    assert!(!stale.status.success() && text(&stale.stderr).contains("run stagehand calibrate first"));
}

#[test]
fn signed_zero_survives_generation_and_loading_in_kahlua() {
    use std::io::Write;
    let lab = project();
    let mut config = fs::OpenOptions::new().append(true).open(lab.path("stagehand.toml")).unwrap();
    writeln!(config, "[calibrate.measure.offset]\nevent = 'move'\nfield = 'offset'").unwrap();
    let mut trace = fs::OpenOptions::new().append(true).open(lab.path("a/events.jsonl")).unwrap();
    let movement = r#"{"source":"client0","kind":"move","offset":-0.0}"#;
    writeln!(trace, "{movement}").unwrap();
    assert!(lab.run(&["calibrate"]).status.success());
    fs::write(
        lab.path("check.lua"),
        r#"
local o = require("Measured").measurements.offset
for _, key in ipairs({"min", "median", "max", "mean"}) do
    assert(1 / o[key] == -math.huge, key)
end
"#,
    )
    .unwrap();
    let out = lab.run(&["unit", "--evidence", "unit-evidence"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
}
