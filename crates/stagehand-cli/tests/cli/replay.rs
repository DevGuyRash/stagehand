use super::{Lab, sim_project, text};
use serde_json::{Value, json};
use std::fs;

#[test]
fn replay_compares_each_sources_measured_window_and_leaves_the_capture_intact() {
    let lab = Lab::quick(20.0);
    let root = sim_project(
        &lab,
        r#"
        return {replay = function(s, span, round)
            assert(s.reserve == nil and s.kind == nil)
            assert(s.label == '";error("executed")--')
            -- A float zero of either sign reaches the model as itself, beside an integer zero.
            assert(s.zero == nil or (s.zero == 0 and 1 / s.zero == math.huge and 1 / s.drift == -math.huge))
            s.stock = s.stock + span / 1000 + round
            return {reserve = s.stock, waste = require("__stagehand_replay_0")}
        end}
    "#,
        "kahlua2",
    );
    // Both the mod and one of its helpers have names a generated entry could otherwise shadow.
    fs::rename(root.join("sim/World.lua"), root.join("sim/__stagehand_replay.lua")).unwrap();
    fs::write(root.join("sim/__stagehand_replay_0.lua"), "return 2").unwrap();
    let toml = root.join("stagehand.toml");
    fs::write(
        &toml,
        fs::read_to_string(&toml).unwrap().replace(r#"module = "World""#, r#"module = "__stagehand_replay""#)
            + r#"
[replay]
snapshot = "store"
outcome = "count"
[replay.metrics]
reserve = {better = "higher"}
waste = {better = "lower", tolerance = 0.5}
"#,
    )
    .unwrap();
    fs::write(root.join("sim-baseline.toml"), "invalid baseline; replay has no record to beat").unwrap();
    let session = lab.path("recording");
    fs::create_dir(&session).unwrap();
    let input = session.join("events.jsonl");
    let events = [
        json!({"kind":"store", "source":"client0","id":"w","clock_ms":1000,"stock":4,"label":"\";error(\"executed\")--","drift":-0.0,"zero":0}),
        json!({"kind":"store", "source":"client1","id":"w","clock_ms":6000,"stock":9,"label":"\";error(\"executed\")--"}),
        json!({"kind":"store","source":"client0","id":"cut","clock_ms":1200}),
        json!({"kind":"session-ready","source":"lab"}),
        json!({"kind":"count","source":"client1","id":"w","clock_ms":7000,"reserve":12,"waste":3}),
        json!({"kind":"count","source":"client0","id":"w","clock_ms":4000,"reserve":6,"waste":2.5}),
        json!({"kind":"store","source":"client2","id":"w","clock_ms":2000,"stock":20,"label":"\";error(\"executed\")--"}),
        json!({"kind":"count","source":"client2","id":"w","clock_ms":3000,"reserve":30,"waste":true}),
        // Windows that cannot be judged are set aside, and the rest still are: an outcome whose snapshot was never
        // seen, and a window with no time in it.
        json!({"kind":"count","source":"client3","id":"lost","clock_ms":5000,"reserve":1,"waste":1}),
        json!({"kind":"store","source":"client4","id":"z","clock_ms":100,"stock":1,"label":"\";error(\"executed\")--"}),
        json!({"kind":"count","source":"client4","id":"z","clock_ms":100,"reserve":1,"waste":1}),
    ].map(|e| e.to_string()).join("\n");
    fs::write(&input, &events).unwrap();
    let run = |name: &str, workers: &str| {
        lab.cmd()
            .arg("replay")
            .arg(&session)
            .arg("--root")
            .arg(&root)
            .arg("--evidence")
            .arg(lab.path(name))
            .args(["--rounds", "3", "--workers", workers, "--no-wait"])
            .output()
            .unwrap()
    };
    for (name, workers) in [("one", "1"), ("two", "2")] {
        let out = run(name, workers);
        assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
        let report: Value = serde_json::from_slice(&fs::read(lab.path(name).join("replay.json")).unwrap()).unwrap();
        // Rounds 0, 1 and 2 add 0, 1 and 2 to the stock and the seconds played. client0: 4 + 3 gives 7 to 9, all
        // over the game's 6 (more reserve is better: kinder). client1: 9 + 1 gives 10 to 12, and the game's 12 is
        // among them (agrees). client2: 20 + 1 gives 21 to 23, all under the game's 30 (harsher). Waste is 2 in every
        // round: the game's 2.5 is within the tolerance of 0.5, its 3 lies above (less waste is better: kinder), and
        // its `true` counts as 1, below (harsher).
        assert_eq!(
            report["comparisons"],
            json!([
                {"snapshot":"client0/w","span_ms":3000.0,"metric":"reserve","game":6.0,"model_min":7.0,"model_mean":8.0,"model_max":9.0,"kinder":1.0,"harsher":0.0,"rounds":3,"verdict":"kinder"},
                {"snapshot":"client0/w","span_ms":3000.0,"metric":"waste","game":2.5,"model_min":2.0,"model_mean":2.0,"model_max":2.0,"kinder":0.0,"harsher":0.0,"rounds":3,"verdict":"agrees"},
                {"snapshot":"client1/w","span_ms":1000.0,"metric":"reserve","game":12.0,"model_min":10.0,"model_mean":11.0,"model_max":12.0,"kinder":0.0,"harsher":2.0 / 3.0,"rounds":3,"verdict":"agrees"},
                {"snapshot":"client1/w","span_ms":1000.0,"metric":"waste","game":3.0,"model_min":2.0,"model_mean":2.0,"model_max":2.0,"kinder":1.0,"harsher":0.0,"rounds":3,"verdict":"kinder"},
                {"snapshot":"client2/w","span_ms":1000.0,"metric":"reserve","game":30.0,"model_min":21.0,"model_mean":22.0,"model_max":23.0,"kinder":0.0,"harsher":1.0,"rounds":3,"verdict":"harsher"},
                {"snapshot":"client2/w","span_ms":1000.0,"metric":"waste","game":1.0,"model_min":2.0,"model_mean":2.0,"model_max":2.0,"kinder":0.0,"harsher":1.0,"rounds":3,"verdict":"harsher"},
            ])
        );
        assert_eq!(report["tally"], json!({"comparisons":6,"agrees":2,"kinder":2,"harsher":2}));
        assert_eq!(
            report["aside"],
            json!([
                {"name":"client3/lost","reason":"an outcome (line 9) whose snapshot was never seen"},
                {"name":"client4/z","reason":"its outcome (line 11) comes no later than its snapshot"},
            ])
        );
        let md = fs::read_to_string(lab.path(name).join("replay.md")).unwrap();
        assert!(
            md.contains("6 metric comparisons: the model agrees in 2, is kinder than the game in every round in 2 and harsher in every round in 2; 1 unfinished windows, 2 set aside."),
            "{md}"
        );
        assert_eq!(report["unfinished"], json!(["client0/cut"]));
    }
    assert_eq!(fs::read_to_string(input).unwrap(), events);
    assert_eq!(fs::read_dir(session).unwrap().count(), 1);
}

#[test]
fn replay_needs_an_observation_a_worker_and_a_measurement_before_judging() {
    let lab = Lab::quick(20.0);
    let root = sim_project(&lab, "return { replay = function() return {} end }", "kahlua2");
    let config = root.join("stagehand.toml");
    fs::write(
        &config,
        fs::read_to_string(&config).unwrap()
            + "\n[replay]\nsnapshot='s'\noutcome='o'\n[replay.metrics]\nlevel={better='higher'}\n",
    )
    .unwrap();
    let session = lab.path("capture");
    fs::create_dir(&session).unwrap();
    let events = session.join("events.jsonl");
    let start = r#"{"kind":"s","source":"server","id":2,"clock_ms":100}"#;
    let end = r#"{"kind":"o","source":"server","id":2,"clock_ms":102,"level":0}"#;
    let run = |name: &str| {
        let out = lab
            .cmd()
            .arg("replay")
            .arg(&session)
            .arg("--root")
            .arg(&root)
            .arg("--evidence")
            .arg(lab.path(name))
            .args(["--no-wait", "--rounds", "1"])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&fs::read(lab.path(name).join("replay.json")).unwrap()).unwrap();
        assert_eq!(report["comparisons"], json!([]));
        (out.status.code(), text(&out.stderr))
    };
    fs::write(&events, start).unwrap();
    let (status, reason) = run("cut");
    assert_eq!(status, Some(1));
    assert!(reason.contains("no complete game window"), "{reason}");

    fs::write(&events, format!("{start}\n{end}")).unwrap();
    lab.set_available(3.0);
    assert_eq!(run("no-room").0, Some(75));
    lab.set_available(20.0);
    let (status, reason) = run("missing");
    assert_eq!(status, Some(1), "{reason}");
    let log = fs::read_to_string(lab.path("missing/simulation/sim.log")).unwrap();
    assert!(log.contains("missing replay metric level"), "{log}");
}

#[test]
fn a_window_whose_rounds_raise_is_set_aside_and_the_others_still_judged() {
    let lab = Lab::quick(20.0);
    let root = sim_project(
        &lab,
        "return { replay = function(s, span, round) if s.boom then error('model broke') end return { level = s.level + round } end }",
        "kahlua2",
    );
    let config = root.join("stagehand.toml");
    fs::write(
        &config,
        fs::read_to_string(&config).unwrap()
            + "\n[replay]\nsnapshot='s'\noutcome='o'\n[replay.metrics]\nlevel={better='higher'}\n",
    )
    .unwrap();
    let session = lab.path("capture");
    fs::create_dir(&session).unwrap();
    let events = [
        json!({"kind":"s","source":"server","id":1,"clock_ms":0,"level":5}),
        json!({"kind":"o","source":"server","id":1,"clock_ms":10,"level":5}),
        json!({"kind":"s","source":"server","id":2,"clock_ms":0,"level":5,"boom":true}),
        json!({"kind":"o","source":"server","id":2,"clock_ms":10,"level":5}),
    ]
    .map(|e| e.to_string())
    .join("\n");
    fs::write(session.join("events.jsonl"), events).unwrap();
    let out = lab
        .cmd()
        .arg("replay")
        .arg(&session)
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("broke"))
        .args(["--no-wait", "--rounds", "2"])
        .output()
        .unwrap();
    // The simulation failed (a round raised), and says so; the window that played is judged all the same.
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let report: Value = serde_json::from_slice(&fs::read(lab.path("broke").join("replay.json")).unwrap()).unwrap();
    // Rounds 0 and 1 give 5 and 6 against the game's 5: one within, one kinder.
    assert_eq!(
        report["comparisons"],
        json!([{"snapshot":"server/1","span_ms":10.0,"metric":"level","game":5.0,"model_min":5.0,"model_mean":5.5,"model_max":6.0,"kinder":0.5,"harsher":0.0,"rounds":2,"verdict":"agrees"}])
    );
    let aside = report["aside"].as_array().unwrap();
    assert_eq!(aside.len(), 1);
    assert_eq!(aside[0]["name"], "server/2");
    assert!(aside[0]["reason"].as_str().unwrap().starts_with("round 0 raised:"), "{aside:?}");
}

#[test]
fn a_model_that_keeps_state_between_rounds_has_no_window_judged() {
    let lab = Lab::quick(20.0);
    let root = sim_project(
        &lab,
        "local calls = 0\nreturn { replay = function(s, span, round) calls = calls + 1 return { level = calls } end }",
        "kahlua2",
    );
    let config = root.join("stagehand.toml");
    fs::write(
        &config,
        fs::read_to_string(&config).unwrap()
            + "\n[replay]\nsnapshot='s'\noutcome='o'\n[replay.metrics]\nlevel={better='higher'}\n",
    )
    .unwrap();
    let session = lab.path("capture");
    fs::create_dir(&session).unwrap();
    let events = [
        json!({"kind":"s","source":"server","id":1,"clock_ms":0}),
        json!({"kind":"o","source":"server","id":1,"clock_ms":10,"level":1}),
        json!({"kind":"s","source":"server","id":2,"clock_ms":0}),
        json!({"kind":"o","source":"server","id":2,"clock_ms":10,"level":1}),
    ]
    .map(|e| e.to_string())
    .join("\n");
    fs::write(session.join("events.jsonl"), events).unwrap();
    let out = lab
        .cmd()
        .arg("replay")
        .arg(&session)
        .arg("--root")
        .arg(&root)
        .arg("--evidence")
        .arg(lab.path("stateful"))
        .args(["--no-wait", "--rounds", "3", "--workers", "1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let report: Value = serde_json::from_slice(&fs::read(lab.path("stateful").join("replay.json")).unwrap()).unwrap();
    // What each round gives depends on the rounds played before it, so no verdict would mean anything.
    assert_eq!(report["comparisons"], json!([]));
    let aside = report["aside"].as_array().unwrap();
    assert_eq!(aside.len(), 2, "{aside:?}");
    for a in aside {
        let reason = a["reason"].as_str().unwrap();
        assert!(reason.starts_with("the simulation's workers check:") && reason.contains("keeps state"), "{reason}");
    }
}

#[test]
fn replay_receives_fixture_booleans_and_judges_one_ulp_beyond_tolerance() {
    use stagehand::session::events::{EventLog, Said, fields, parse};

    let lab = Lab::quick(20.0);
    let root = sim_project(
        &lab,
        r#"
        return {replay = function(state)
            assert(state.indoors == false and state.checked == true and state.label == "a_b")
            return {level = 1 + 2^-52}
        end}
    "#,
        "kahlua2",
    );
    let config = root.join("stagehand.toml");
    fs::write(
        &config,
        fs::read_to_string(&config).unwrap()
            + &format!(
                "\n[replay]\nsnapshot='s'\noutcome='o'\n[replay.metrics]\nlevel={{better='higher', tolerance={:e}}}\n",
                3.0 * 2.0_f64.powi(-54)
            ),
    )
    .unwrap();
    let session = lab.path("capture");
    fs::create_dir(&session).unwrap();
    let log = EventLog::create(&session.join("events.jsonl")).unwrap();
    for line in [
        "[STAGEHAND] EV s id=true clock_ms=1 indoors=false checked=true label=a_b",
        "[STAGEHAND] EV o id=true clock_ms=2 level=1",
    ] {
        let Some(Said::Event { kind, text }) = parse(line) else { panic!("{line}") };
        log.emit("server", &kind, Value::Object(fields(&text)));
    }
    drop(log);
    let out = lab
        .cmd()
        .arg("replay")
        .arg(session)
        .arg("--root")
        .arg(root)
        .arg("--evidence")
        .arg(lab.path("evidence"))
        .args(["--rounds", "2", "--no-wait"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    let report: Value = serde_json::from_slice(&fs::read(lab.path("evidence/replay.json")).unwrap()).unwrap();
    let row = &report["comparisons"][0];
    assert_eq!(row["snapshot"], "server/true");
    // The model is one ULP above 1 and the tolerance is three quarters of that ULP.
    assert_eq!(row["model_min"], 1.0 + 2.0_f64.powi(-52));
    assert_eq!(row["verdict"], "kinder");
    assert_eq!(row["kinder"], 1.0);
}
