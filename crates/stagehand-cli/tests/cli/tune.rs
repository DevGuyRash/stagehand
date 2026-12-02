use super::*;

const POLICY: &str =
    "-- stagehand tune\nreturn {\n    [\"retry--gain\"] = 1, --[policy] decision\n    [\"fixed\"] = 07,\n}\n";
const CONFIG: &str = r#"
[tune]
file = "sim/Policy.lua"
metric = "cost"
direction = "minimize"
train_rounds = 4
validation_rounds = 8
passes = 2
margin = 1
[tune.parameters.retry--gain]
min = 1
max = 3
factor = 2
"#;

fn project(lab: &Lab, target: &str) -> PathBuf {
    let world = format!(
        r#"
local policy = require "Policy"
return {{ scenarios = {{"stream"}}, play = function(s, round, settings)
    local gain = policy["retry--gain"]
    local cost = math.abs(({target}) - gain) + round % 2
    return {{ passed = gain == 3, fingerprint = ZombRand(100000), metrics = {{ cost = cost }} }}
end }}
"#
    );
    let root = sim_project(lab, &world, "kahlua2");
    let config = root.join("stagehand.toml");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + CONFIG).unwrap();
    std::fs::write(root.join("sim/Policy.lua"), POLICY).unwrap();
    root
}

fn run(lab: &Lab, root: &Path, evidence: &str, args: &[&str]) -> Output {
    lab.cmd()
        .arg("tune")
        .arg("--root")
        .arg(root)
        .arg("--evidence")
        .arg(lab.path(evidence))
        .args(["--seed", "17", "--no-wait"])
        .args(args)
        .output()
        .unwrap()
}

/// The journal's one event of this kind.
fn event<'a>(log: &'a [serde_json::Value], kind: &str) -> &'a serde_json::Value {
    let mut found = log.iter().filter(|e| e["event"] == kind);
    let one = found.next().unwrap_or_else(|| panic!("no {kind} event"));
    assert!(found.next().is_none(), "more than one {kind} event");
    one
}

fn journal(lab: &Lab, evidence: &str) -> Vec<serde_json::Value> {
    std::fs::read_to_string(lab.path(evidence).join("tune.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn tune_repeats_the_search_across_worker_counts_and_writes_the_winner_into_the_mod() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let policy = root.join("sim/Policy.lua");
    let preview = run(&lab, &root, "preview", &["--workers", "1"]);
    assert!(preview.status.success(), "{}{}", text(&preview.stdout), text(&preview.stderr));
    assert_eq!(std::fs::read_to_string(&policy).unwrap(), POLICY);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    let apply = run(&lab, &root, "apply", &["--workers", "2", "--write"]);
    assert!(apply.status.success(), "{}{}", text(&apply.stdout), text(&apply.stderr));
    assert_eq!(std::fs::read_to_string(&policy).unwrap(), POLICY.replace("= 1,", "= 3,"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&policy).unwrap().permissions().mode() & 0o777, 0o640);
    }
    assert!(text(&apply.stdout).contains("moved retry--gain from 1 to 2: training 10 to 6"), "{}", text(&apply.stdout));

    let a = journal(&lab, "preview");
    let b = journal(&lab, "apply");
    // Training rounds 8 to 11 (past the six the record plays and the eight held out) contribute two odd-round
    // penalties; at gains 1, 2 and 3 their other costs are 8, 4 and 0. The second pass tries gain 1 again, which
    // is not played twice. The eight held-out rounds contribute four penalties and other costs 16 or 0, gain 3
    // better in every one: a chance of 1 / 2^8 that values no better would be.
    let scores = |j: &[serde_json::Value]| {
        j.iter().filter(|e| e["event"] == "score").map(|e| e["score"].as_f64().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(scores(&a), [10., 6., 10., 2., 20., 4.]);
    assert_eq!(a.iter().filter(|e| e["cached"] == true).count(), 1);
    assert_eq!(a[1..a.len() - 1], b[1..b.len() - 1]);
    assert_eq!(a[0]["train_first"], 8);
    assert_eq!(a[0]["seed"], 17);
    let v = event(&a, "validation");
    assert_eq!((&v["wins"], &v["losses"], &v["accepted"]), (&8.into(), &0.into(), &true.into()));
    assert!((v["chance"].as_f64().unwrap() - 1.0 / 256.0).abs() < 1e-15);
    // Gain 3 passes every round the record plays, where gain 1 passes none: nothing lost.
    assert_eq!(event(&a, "record")["taken"], true);
    for trial in 1..=6 {
        let evidence = format!("preview/trial-{trial}");
        let one = sim_json(&lab, &evidence);
        let two = sim_json(&lab, &format!("apply/trial-{trial}"));
        for r in one["rounds"].as_array().unwrap() {
            assert_eq!(fingerprint(&two, "stream", r["round"].as_u64().unwrap()), r["fingerprint"].as_str().unwrap());
        }
    }
    // Ordinary play reads the actual persisted constants with no settings override.
    let plain = sim(&lab, &root, "plain", &[]);
    assert!(plain.status.success(), "{}", text(&plain.stderr));
    let again = run(&lab, &root, "again", &["--write"]);
    assert!(again.status.success());
    assert!(text(&again.stdout).contains("no training gain"));
}

#[test]
fn tune_rejects_overfitting_and_preserves_the_file_on_machine_or_model_failures() {
    let lab = Lab::quick(20.0);
    // Training rounds (8 on) want gain 3; the held-out rounds (0 to 7) want gain 1.
    let root = project(&lab, "round < 8 and 1 or 3");
    let policy = root.join("sim/Policy.lua");
    let out = run(&lab, &root, "overfit", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "overfit");
    let v = event(&log, "validation");
    assert_eq!(
        (&v["initial_score"], &v["candidate_score"], &v["accepted"]),
        (&4.0.into(), &20.0.into(), &false.into())
    );
    assert_eq!(std::fs::read_to_string(&policy).unwrap(), POLICY);

    lab.set_available(1.0);
    assert_eq!(run(&lab, &root, "blocked", &["--write"]).status.code(), Some(75));
    lab.set_available(20.0);
    for (i, result) in ["error('broken round')", "return {passed = false}"].iter().enumerate() {
        std::fs::write(
            root.join("sim/World.lua"),
            format!("return {{ scenarios={{'a'}}, play=function() {result} end }}"),
        )
        .unwrap();
        assert_eq!(run(&lab, &root, &format!("bad{i}"), &["--write"]).status.code(), Some(1));
        assert_eq!(std::fs::read_to_string(&policy).unwrap(), POLICY);
    }
}

#[test]
fn tune_refuses_a_facts_output_even_if_it_looks_like_an_opted_in_constants_file() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + "\n[facts]\nmodule='sim/Policy.lua'\n")
        .unwrap();
    let out = run(&lab, &root, "bad", &["--write"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("overlaps"));
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
    // Nor what calibration measured from play.
    let measured = "\n[calibrate]\nmodule='sim/Policy.lua'\nruns=['r']\n[calibrate.measure.t]\nevent='e'\nsampling='run'\nfield='f'\n";
    std::fs::write(
        &config,
        std::fs::read_to_string(&config).unwrap().replace("\n[facts]\nmodule='sim/Policy.lua'\n", measured),
    )
    .unwrap();
    let out = run(&lab, &root, "measured", &["--write"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("overlaps"), "{}", text(&out.stderr));
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn tune_counts_passes_and_requires_the_gain_to_reach_the_margin_on_both_blocks() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    // One step of +2 reaches gain 3: then all ten training rounds and all eight held-out rounds pass, against
    // none at gain 1. A margin of nine takes the training gain of ten but not the held-out gain of eight.
    let by_passes = std::fs::read_to_string(&config)
        .unwrap()
        .replace("metric = \"cost\"\n", "")
        .replace("direction = \"minimize\"\n", "")
        .replace("train_rounds = 4", "train_rounds = 10")
        .replace("factor = 2", "step = 2")
        .replace("margin = 1", "margin = 9");
    std::fs::write(&config, &by_passes).unwrap();
    let out = run(&lab, &root, "margin", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "margin");
    let holdout = event(&log, "validation");
    assert_eq!(holdout["initial_score"], 0.0);
    assert_eq!(holdout["candidate_score"], 8.0);
    assert_eq!(holdout["accepted"], false);
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
    std::fs::write(&config, by_passes.replace("margin = 9", "margin = 8")).unwrap();
    let out = run(&lab, &root, "threshold", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY.replace("= 1,", "= 3,"));
}

#[test]
fn tune_takes_no_candidate_that_loses_rounds_the_record_holds() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    // Gain 3 costs nothing, but only gain 1 passes after round 1.
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
local policy = require "Policy"
return { scenarios = {"stream"}, play = function(s, round)
    local gain = policy["retry--gain"]
    return { passed = gain == 1 or round < 2, fingerprint = ZombRand(100000), metrics = { cost = math.abs(3 - gain) } }
end }
"#,
    )
    .unwrap();
    let record = sim(&lab, &root, "record", &["--record"]);
    assert!(record.status.success(), "{}", text(&record.stderr));
    let out = run(&lab, &root, "guarded", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("loses what the project's record holds"), "{}", text(&out.stdout));
    let log = journal(&lab, "guarded");
    // The eight held-out rounds cost 2 each at gain 1 and nothing at gain 3.
    let v = event(&log, "validation");
    assert_eq!((&v["initial_score"], &v["candidate_score"], &v["accepted"]), (&16.0.into(), &0.0.into(), &true.into()));
    // The record holds all six rounds: gain 3 passes two of them, gain 1 all six.
    // The scenario's own check names the loss: two of its six recorded rounds pass.
    let record = event(&log, "record");
    let losses: Vec<String> = serde_json::from_value(record["losses"].clone()).unwrap();
    assert_eq!(losses.len(), 1, "{losses:?}");
    assert!(losses[0].starts_with("stream: 2/6 passed, recorded 6"), "{losses:?}");
    assert_eq!(record["taken"], false);
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn tune_writes_the_value_its_steps_meant_and_says_when_nothing_moved_the_score() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "1.3");
    let config = root.join("stagehand.toml");
    let stepped = std::fs::read_to_string(&config)
        .unwrap()
        .replace("factor = 2", "step = 0.1")
        .replace("passes = 2", "passes = 3")
        .replace("margin = 1", "margin = 0");
    std::fs::write(&config, &stepped).unwrap();
    let out = run(&lab, &root, "stepped", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    // Three steps of 0.1 from 1 reach 1.3; in binary floating point 1 + 0.1 + 0.1 + 0.1 is 1.3000000000000003.
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY.replace("= 1,", "= 1.3,"));

    std::fs::write(
        root.join("sim/World.lua"),
        "return { scenarios = {'stream'}, play = function() return { passed = true, metrics = { cost = 1 } } end }",
    )
    .unwrap();
    let out = run(&lab, &root, "deaf", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("no candidate changed the score"), "{}", text(&out.stdout));
}

#[test]
fn tune_holds_each_scenario_to_the_record_even_where_the_start_already_fails_it() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let world = |a: &str, b: &str| {
        format!(
            r#"
local policy = require "Policy"
return {{ scenarios = {{"a", "b"}}, play = function(s, round)
    local gain = policy["retry--gain"]
    local passed
    if s == "a" then passed = ({a}) else passed = ({b}) end
    return {{ passed = passed, fingerprint = ZombRand(100000), metrics = {{ cost = math.abs(3 - gain) }} }}
end }}
"#
        )
    };
    std::fs::write(root.join("sim/World.lua"), world("true", "true")).unwrap();
    assert!(sim(&lab, &root, "record", &["--record"]).status.success());
    // Now the starting values lose round 4 of a, and gain 3 loses all of b.
    std::fs::write(root.join("sim/World.lua"), world("round ~= 4", "gain == 1")).unwrap();
    let out = run(&lab, &root, "start-fails", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "start-fails");
    let record = event(&log, "record");
    let losses: Vec<String> = serde_json::from_value(record["losses"].clone()).unwrap();
    assert_eq!(losses.len(), 1, "{losses:?}");
    assert!(losses[0].starts_with("b: 0/6 passed, recorded 6"), "{losses:?}");
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn tune_draws_its_rounds_from_what_it_searches_unless_given_a_seed() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let preview = |name: &str| {
        let out = lab
            .cmd()
            .arg("tune")
            .arg("--root")
            .arg(&root)
            .arg("--evidence")
            .arg(lab.path(name))
            .arg("--no-wait")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
        journal(&lab, name)[0]["seed"].clone()
    };
    let first = preview("first");
    assert_eq!(first, preview("again"));
    assert_eq!(journal(&lab, "first")[0]["seed_given"], false);
    let config = root.join("stagehand.toml");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap().replace("passes = 2", "passes = 3")).unwrap();
    let changed = preview("changed");
    assert_ne!(first, changed);
    // So does a change to the model: its rounds are new to it.
    // The same project in another folder searches the same rounds.
    let elsewhere = lab.path("elsewhere");
    std::fs::create_dir_all(elsewhere.join("sim")).unwrap();
    std::fs::create_dir_all(elsewhere.join("mod")).unwrap();
    for file in ["stagehand.toml", "sim/World.lua", "sim/Policy.lua"] {
        std::fs::copy(root.join(file), elsewhere.join(file)).unwrap();
    }
    let out = lab
        .cmd()
        .arg("tune")
        .arg("--root")
        .arg(&elsewhere)
        .arg("--evidence")
        .arg(lab.path("moved"))
        .arg("--no-wait")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(journal(&lab, "moved")[0]["seed"], changed);
    let world = root.join("sim/World.lua");
    std::fs::write(&world, std::fs::read_to_string(&world).unwrap() + "-- the model changed\n").unwrap();
    assert_ne!(changed, preview("model"));
}

#[test]
fn tune_refuses_a_file_the_shipped_require_would_not_find_first() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    std::fs::create_dir_all(root.join("sim/lib")).unwrap();
    std::fs::write(root.join("sim/lib/Policy.lua"), POLICY).unwrap();
    let config = root.join("stagehand.toml");
    let text_of = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        text_of
            .replace("roots = [\"sim\"]", "roots = [\"sim\", \"sim/lib\"]")
            .replace("file = \"sim/Policy.lua\"", "file = \"sim/lib/Policy.lua\""),
    )
    .unwrap();
    let out = run(&lab, &root, "shadowed", &["--write"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("before tune.file"), "{}", text(&out.stderr));
}

#[test]
fn tune_takes_no_candidate_whose_record_run_fails_where_the_start_passes() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    // Both values lose hunted round 40; gain 3 never ends it, so its worker runs out of instructions there.
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
local policy = require "Policy"
return { scenarios = {"stream"}, play = function(s, round)
    local gain = policy["retry--gain"]
    if gain == 3 and round == 40 then while true do end end
    return { passed = round ~= 40, fingerprint = ZombRand(100000), metrics = { cost = math.abs(3 - gain) } }
end }
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("sim-baseline.toml"),
        "rounds = 6\nseed = 0\n[passed]\nstream = 6\n[[hunted]]\nscenario = \"stream\"\nround = 40\npassed = false\n",
    )
    .unwrap();
    assert!(sim(&lab, &root, "plain", &[]).status.success());
    let out = run(&lab, &root, "endless", &["--write", "--workers", "1", "--instructions", "3000000"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "endless");
    // Training starts past hunted round 40 and the held-out rounds end at 7, so only the record plays round 40.
    assert_eq!(log[0]["train_first"], 41);
    let record = event(&log, "record");
    let losses: Vec<String> = serde_json::from_value(record["losses"].clone()).unwrap();
    assert!(losses.iter().any(|l| l.starts_with("workers: ")), "{losses:?}");
    assert_eq!(record["taken"], false);
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn tune_keeps_its_evidence_out_of_the_code_it_watches_and_lets_roots_repeat() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    // Evidence inside a [sim] root holds the trials' copies of the file, which are not the simulation's code.
    let out = run(&lab, &root, "proj/sim/tune-run", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY.replace("= 1,", "= 3,"));
    // A root named twice finds the same file first both times.
    std::fs::write(root.join("sim/Policy.lua"), POLICY).unwrap();
    let config = root.join("stagehand.toml");
    std::fs::write(
        &config,
        std::fs::read_to_string(&config).unwrap().replace("roots = [\"sim\"]", "roots = [\"sim\", \"./sim\"]"),
    )
    .unwrap();
    let out = run(&lab, &root, "twice", &[]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    // Three held-out rounds of one scenario: three wins of three come by chance 1/8, so no gain could ever show.
    std::fs::write(
        &config,
        std::fs::read_to_string(&config).unwrap().replace("validation_rounds = 8", "validation_rounds = 3"),
    )
    .unwrap();
    let out = run(&lab, &root, "few", &[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("3 held-out rounds could never show a gain beyond chance"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn tune_tests_the_magnitude_of_losses_alongside_wins() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    std::fs::write(
        &config,
        std::fs::read_to_string(&config)
            .unwrap()
            .replace(r#"direction = "minimize""#, r#"direction = "maximize""#)
            .replace("validation_rounds = 8", "validation_rounds = 13")
            .replace("passes = 2", "passes = 1"),
    )
    .unwrap();
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
        local gain = require("Policy")["retry--gain"]
        return {scenarios={"stream"}, play=function(_, round)
            local score = 0
            if gain > 1 then
                if round == 12 then score = -3.5 else score = 1 end
            end
            return {passed=true, metrics={cost=score}}
        end}
    "#,
    )
    .unwrap();
    let out = run(&lab, &root, "skewed", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "skewed");
    let v = event(&log, "validation");
    assert_eq!(v["candidate_score"], 8.5);
    // The flipped subset sums to <= 0 when empty or when it has the -3.5 and 0 to 3 of the 12 others.
    // That is (1 + 1 + 12 + 66 + 220) / 8192. A sign-only test would count just 14 / 8192.
    assert_eq!(v["chance"], 300.0 / 8192.0);
    assert_eq!(v["accepted"], false);
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[cfg(unix)]
#[test]
fn tune_rejects_file_and_directory_aliases_to_the_tuned_module() {
    use std::os::unix::fs::symlink;
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let alias = root.join("sim/Alias.lua");
    symlink("Policy.lua", &alias).unwrap();
    let out = run(&lab, &root, "file-alias", &["--write"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("aliases tune.file"), "{}", text(&out.stderr));
    std::fs::remove_file(alias).unwrap();
    symlink(".", root.join("sim/other")).unwrap();
    let out = run(&lab, &root, "dir-alias", &["--write"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("aliases a directory containing tune.file"), "{}", text(&out.stderr));
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn tune_plays_the_saved_seed_and_its_hunted_rounds() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
        local gain = require("Policy")["retry--gain"]
        return {scenarios={"stream"}, play=function(_, round)
            return {passed=round ~= 40 or gain ~= 3, metrics={cost=3-gain}}
        end}
    "#,
    )
    .unwrap();
    std::fs::write(
        root.join("sim-baseline.toml"),
        "rounds=6\nseed=89\n[passed]\nstream=6\n[[hunted]]\nscenario='stream'\nround=40\npassed=true\n",
    )
    .unwrap();
    let out = run(&lab, &root, "record-seed", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "record-seed");
    let record = event(&log, "record");
    assert_eq!(record["taken"], false);
    for trial in record["trials"].as_array().unwrap() {
        let played = sim_json(&lab, &format!("record-seed/{}", trial.as_str().unwrap()));
        assert_eq!(played["plan"]["seed"], 89);
        assert_eq!(played["plan"]["extra"][0]["round"], 40);
    }
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn tune_refuses_to_write_when_the_record_changes_during_search() {
    let lab = Lab::quick(1.0);
    let root = project(&lab, "3");
    let baseline = root.join("sim-baseline.toml");
    let record = "rounds=6\nseed=0\n[passed]\nstream=6\n";
    std::fs::write(&baseline, record).unwrap();
    let child = lab
        .cmd()
        .arg("tune")
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("changed"))
        .args(["--seed", "17", "--write", "--wait-max", "15"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    lab.spawned.borrow_mut().push(child.id());
    // The first trial's folder is made before it waits at the memory gate, which it cannot pass at 1 GiB; by then
    // tune has already captured the record.
    let started = wait_for(|| lab.path("changed/trial-1").is_dir().then_some(()), Duration::from_secs(10));
    std::fs::write(&baseline, format!("# edited while tune waited\n{record}")).unwrap();
    lab.set_available(20.0);
    let (out, _) = finish(child, Duration::from_secs(30));
    assert!(started.is_some(), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("simulation baseline changed during search"), "{}", text(&out.stdout));
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn a_declared_gain_bound_accounts_for_rare_large_losses() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    let base = std::fs::read_to_string(&config)
        .unwrap()
        .replace("validation_rounds = 8", "validation_rounds = 20")
        .replace("[tune]\n", "[tune]\nround_gain_bound = 100\n");
    std::fs::write(&config, &base).unwrap();
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
        local gain = require("Policy")["retry--gain"]
        return {scenarios={"stream"}, play=function()
            return {passed=true, metrics={cost= gain == 1 and 1 or 0}}
        end}
    "#,
    )
    .unwrap();
    let preview = run(&lab, &root, "bounded", &["--write"]);
    assert!(preview.status.success(), "{}{}", text(&preview.stdout), text(&preview.stderr));
    let log = journal(&lab, "bounded");
    let v = event(&log, "validation");
    // Each observed gain is +1. The eight factors are 1 + j/800 for j from 1 through 8.
    let chance = 8.0 / (1..=8).map(|j| (1.0 + f64::from(j) / 800.0).powi(20)).sum::<f64>();
    assert!((v["chance"].as_f64().unwrap() - chance).abs() < 1e-13);
    assert_eq!(v["accepted"], false);
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
    std::fs::write(&config, base.replace("bound = 100", "bound = 0.5")).unwrap();
    let out = run(&lab, &root, "violated", &["--write"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(text(&out.stdout).contains("exceeds round_gain_bound"));
}

#[test]
fn tune_counts_the_exact_sign_flips_for_twenty_rounds_when_affordable() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    let base = std::fs::read_to_string(&config).unwrap().replace("validation_rounds = 8", "validation_rounds = 20");
    std::fs::write(&config, base).unwrap();
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
        local gain = require("Policy")["retry--gain"]
        return {scenarios={"stream","mirror"}, play=function(_, round)
            local cost = 1
            if gain ~= 1 then
                if round < 4 then cost = 2 else cost = 0 end
            end
            return {passed=true, metrics={cost=cost}}
        end}
    "#,
    )
    .unwrap();
    let out = run(&lab, &root, "twenty", &[]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "twenty");
    let v = event(&log, "validation");
    // Both scenarios move together within each round. At most four losses among twenty fair signs gives
    // (1+20+190+1140+4845) / 2^20.
    assert_eq!(v["chance"], 6196.0 / 1_048_576.0);
    assert_eq!(v["accepted"], true);
}

#[test]
fn record_lock_failure_still_produces_sim_and_report() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    std::fs::create_dir_all(root.join(".lab")).unwrap();
    let lock = std::fs::File::create(root.join(".lab/tune.lock")).unwrap();
    lock.try_lock().unwrap();
    let out = sim(&lab, &root, "locked", &["--record"]);
    assert_eq!(out.status.code(), Some(1), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(sim_json(&lab, "locked")["rounds"].is_array());
    let report = report_of(&lab, "locked");
    let checks = report["checks"].as_array().unwrap();
    assert!(checks.iter().any(|c| c["name"] == "record"
        && c["status"] == "FAILED"
        && c["detail"].as_str().unwrap().contains("another sim --record or tune")));
    assert!(!root.join("sim-baseline.toml").exists());
}

#[test]
fn tune_ignores_private_trees_but_cannot_validate_using_an_alias_inside_them() {
    let lab = Lab::quick(20.0);
    let original = project(&lab, "3");
    let ancestor = lab.path(".git/projects/.lab");
    std::fs::create_dir_all(&ancestor).unwrap();
    let root = ancestor.join("proj");
    std::fs::rename(original, &root).unwrap();
    let hidden = root.join("sim/.lab");
    std::fs::create_dir_all(&hidden).unwrap();
    std::fs::write(hidden.join("Old.lua"), "this is stale evidence").unwrap();
    let out = lab.cmd().args(["tune", "--root"]).arg(&root).args(["--seed", "17", "--no-wait"]).output().unwrap();
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    #[cfg(unix)]
    std::os::unix::fs::symlink("../Policy.lua", hidden.join("Alias.lua")).unwrap();
    #[cfg(not(unix))]
    std::fs::write(hidden.join("Alias.lua"), "return 1").unwrap();
    let model = root.join("sim/World.lua");
    let old = std::fs::read_to_string(&model).unwrap();
    std::fs::write(model, format!("pcall(require, '.lab/Alias')\n{old}")).unwrap();
    let out = run(&lab, &root, "hidden", &["--write"]);
    assert_eq!(out.status.code(), Some(1), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("tune cannot require .lab/Alias"));
    assert_eq!(std::fs::read_to_string(root.join("sim/Policy.lua")).unwrap(), POLICY);
}

#[test]
fn a_single_pass_scenario_uses_the_exact_non_tied_sign_tail() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    let base = std::fs::read_to_string(&config)
        .unwrap()
        .replace(r#"metric = "cost""#, "")
        .replace(r#"direction = "minimize""#, "")
        .replace("validation_rounds = 8", "validation_rounds = 20");
    std::fs::write(config, base).unwrap();
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
        local changed = require("Policy")["retry--gain"] ~= 1
        return {scenarios={"stream"}, play=function(_, round)
            local pass = false
            if round >= 20 or round < 12 then pass = changed
            elseif round < 14 then pass = not changed end
            return {passed=pass}
        end}
    "#,
    )
    .unwrap();
    let out = run(&lab, &root, "sign", &["--write"]);
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let log = journal(&lab, "sign");
    let v = event(&log, "validation");
    // There are twelve wins, two losses, and six ties. The fair upper tail is
    // (C(14,0) + C(14,1) + C(14,2)) / 2^14.
    assert!((v["chance"].as_f64().unwrap() - 106.0 / 16_384.0).abs() < 1e-15);
    assert_eq!(v["accepted"], true);
}

#[test]
fn several_pass_scenarios_use_the_wider_mixture_at_the_attainable_round_counts() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    let base = std::fs::read_to_string(&config)
        .unwrap()
        .replace(r#"metric = "cost""#, "")
        .replace(r#"direction = "minimize""#, "");
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
        local changed = require("Policy")["retry--gain"] ~= 1
        return {scenarios={"a","b","c","d","e"}, play=function(s)
            return {passed=changed and s == "a"}
        end}
    "#,
    )
    .unwrap();
    std::fs::write(&config, &base).unwrap();
    let out = run(&lab, &root, "eight", &[]);
    assert_eq!(out.status.code(), Some(1), "{}{}", text(&out.stdout), text(&out.stderr));
    assert!(text(&out.stdout).contains("at least 9"));
    for (n, accepted) in [(32, false), (33, true)] {
        std::fs::write(&config, base.replace("validation_rounds = 8", &format!("validation_rounds = {n}"))).unwrap();
        let evidence = format!("rounds-{n}");
        let out = run(&lab, &root, &evidence, &[]);
        assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
        let log = journal(&lab, &evidence);
        let v = event(&log, "validation");
        // Each round gains one pass out of five. The uniform mixture wealth is
        // the average of (1 + j/40)^n for j from 1 through 8.
        let chance = 8.0 / (1..=8).map(|j| (1.0 + f64::from(j) / 40.0).powi(n)).sum::<f64>();
        assert!((v["chance"].as_f64().unwrap() - chance).abs() < 1e-14);
        assert_eq!(v["accepted"], accepted);
    }
}

#[test]
fn tune_resampling_repeats_the_validation_judgment() {
    let lab = Lab::quick(20.0);
    let root = project(&lab, "3");
    let config = root.join("stagehand.toml");
    let base = std::fs::read_to_string(&config).unwrap().replace("validation_rounds = 8", "validation_rounds = 40");
    std::fs::write(config, base).unwrap();
    std::fs::write(
        root.join("sim/World.lua"),
        r#"
        local changed = require("Policy")["retry--gain"] ~= 1
        return {scenarios={"stream"}, play=function(_, round)
            local cost = 2
            if changed then
                if round < 4 then cost = 3 else cost = 0 end
            end
            return {passed=true, metrics={cost=cost}}
        end}
    "#,
    )
    .unwrap();
    let preview = |name, workers| {
        let out = run(&lab, &root, name, &["--workers", workers]);
        assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
        event(&journal(&lab, name), "validation").clone()
    };
    let first = preview("one", "1");
    assert_eq!(first, preview("two", "2"));
    assert!(first["resampling_seed"].is_u64());
    assert_eq!(first["accepted"], true);
}
