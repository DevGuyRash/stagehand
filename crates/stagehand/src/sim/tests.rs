use super::*;

/// The driver run in-process over a module written to a folder of its own: every line the workers printed, read
/// back as the lab reads the child's output.
fn drive(module: &str, args: &[&str], workers: usize) -> Collected {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Sim.lua"), module).unwrap();
    let require = kahlua::runner::Require::new([dir.path().to_path_buf()]);
    let mut args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    args.insert(0, "module=Sim".into());
    let results = kahlua::pool::run(
        workers,
        |lua, _| require.register(lua),
        &kahlua::Script { source: DRIVER, name: Some("stagehand-sim") },
        &args,
    );
    let mut collected = Collected::default();
    for (index, result) in results.iter().enumerate() {
        for line in &result.lines {
            collected.take(&format!("{index}\t{line}"));
        }
        collected.workers.push(WorkerEnd {
            index,
            status: if result.error.is_none() { "ok".into() } else { "error".into() },
            instructions: result.instructions,
            wall_ms: 0,
            error: result.error.as_ref().map(|e| e.to_string()).unwrap_or_default(),
        });
    }
    collected
}

#[test]
fn zomb_rand_draws_what_java_util_random_draws_from_the_rounds_seed() {
    // Bounds of every kind: powers of two (Java's shortcut), others (its rejection loop, which a bound just over 2^30
    // runs about every other draw), two-argument ranges, and the empty and backwards ranges that answer `low`.
    let module = r#"
        local Sim = { scenarios = { "draws", "more draws" } }
        function Sim.play(_, round)
            local out = {}
            for _, bound in ipairs({ 1, 2, 7, 64, 1000, 1073741824, 2147483647, 1500000001 }) do
                out[#out + 1] = tostring(ZombRand(bound))
            end
            local over = {}
            for i = 1, 16 do over[i] = tostring(ZombRand(1073741825)) end
            out[#out + 1] = table.concat(over, ",")
            out[#out + 1] = tostring(ZombRand(-5, 5))
            out[#out + 1] = tostring(ZombRand(3, 3))
            out[#out + 1] = tostring(ZombRand(9, 2))
            out[#out + 1] = tostring(ZombRand(10.9))
            out[#out + 1] = tostring(ZombRandFloat())
            out[#out + 1] = tostring(ZombRandFloat(2, 4))
            return { passed = true, note = table.concat(out, " ") }
        end
        return Sim
    "#;
    let c = drive(module, &["rounds=3", "seed=12345"], 1);
    assert_eq!(c.rounds.len(), 6, "{:?}", c.malformed);
    let mut seeds = BTreeSet::new();
    for r in &c.rounds {
        seeds.insert(r.seed);
        let mut java = kahlua_java::Random::new(r.seed as i64);
        let mut want: Vec<String> = [1, 2, 7, 64, 1000, 1073741824, 2147483647, 1500000001]
            .iter()
            .map(|&b| java.next_int_bound(b).unwrap().to_string())
            .collect();
        want.push((0..16).map(|_| java.next_int_bound(1073741825).unwrap().to_string()).collect::<Vec<_>>().join(","));
        want.push((-5 + java.next_int_bound(10).unwrap()).to_string());
        want.push("3".into());
        want.push("9".into());
        want.push(java.next_int_bound(10).unwrap().to_string());
        let got: Vec<&str> = r.note.split(' ').collect();
        assert_eq!(
            got[..13],
            want.iter().map(String::as_str).collect::<Vec<_>>()[..],
            "{} round {}",
            r.scenario,
            r.round
        );
        assert_eq!(got[13].parse::<f64>().unwrap(), java.next_double());
        assert_eq!(got[14].parse::<f64>().unwrap(), 2.0 + java.next_double() * 2.0);
    }
    assert_eq!(seeds.len(), 6, "every round has a seed of its own");
}

/// The round seed as the README describes it, on kahlua-java's own `java.util.Random`: the run's seed, then the
/// scenario's name (hashed by 131s, below 2^44), then the round, each mixed in by a generator started from what came
/// before plus the part, drawing 30 bits and then 16.
fn round_seed(run: u64, name: &str, round: u64) -> u64 {
    let mix = |a: u64, b: u64| {
        let mut random = kahlua_java::Random::new(((a + b) % (1 << 46)) as i64);
        let high = random.next_bits(30) as u32 as u64;
        let low = random.next_bits(16) as u32 as u64;
        (high * 65536 + low) % (1 << 46)
    };
    let hash = name.encode_utf16().fold(0u64, |h, unit| (h * 131 + unit as u64) % (1 << 44));
    mix(mix(mix(0, run), hash), round)
}

#[test]
fn a_rounds_seed_is_made_from_the_runs_seed_the_scenarios_name_and_the_round() {
    let module = "return { scenarios = { 'a', 'Aa', 'BB' }, play = function() return true end }";
    let seeds = |run: &str| -> BTreeMap<(String, u64), u64> {
        drive(module, &["rounds=3", run], 1).rounds.iter().map(|r| ((r.scenario.clone(), r.round), r.seed)).collect()
    };
    let five = seeds("seed=5");
    assert_eq!(five.len(), 9);
    for ((name, round), seed) in &five {
        assert_eq!(*seed, round_seed(5, name, *round), "{name} round {round}");
    }
    // Names whose 31-hashes collide ("Aa" and "BB") draw apart, and another run seed is not this one shifted by rounds.
    assert_ne!(five[&("Aa".to_string(), 0)], five[&("BB".to_string(), 0)]);
    let zero: BTreeSet<u64> = seeds("seed=0").into_values().collect();
    let shifted: BTreeSet<u64> = seeds("seed=7919").into_values().collect();
    assert!(zero.is_disjoint(&shifted));
}

#[test]
fn a_play_that_keeps_state_between_rounds_is_caught_by_playing_a_round_again() {
    let leaky = r#"
        local played = 0
        return { scenarios = { "a", "b" }, play = function() played = played + 1 return { passed = true, fingerprint = played } end }
    "#;
    let c = drive(leaky, &["rounds=3"], 1);
    assert_eq!(c.replays.len(), 1);
    let replay = &c.replays[0];
    assert_eq!((replay.scenario.as_str(), replay.round, replay.same, replay.after), ("a", 0, false, 5));
    let j = judge(&plan(Mode::Every, 3), None, &c, 1.0, Path::new("sim.log"));
    assert_eq!(j.checks[0].status, Status::Failed);
    assert!(
        j.checks[0].detail.contains("a round 0 went another way when its worker played it again after 5 other rounds")
    );
    // One that draws from its round's own seed (ZombRand and math.random alike) plays a round again the same way.
    let honest = r#"
        return { scenarios = { "a", "b" }, play = function() return { passed = true, fingerprint = ZombRand(1000) .. ":" .. math.random(1000) } end }
    "#;
    let c = drive(honest, &["rounds=3"], 1);
    assert!(c.replays[0].same, "{:?}", c.replays[0]);
    assert_eq!(judge(&plan(Mode::Every, 3), None, &c, 1.0, Path::new("sim.log")).checks[0].status, Status::Passed);
}

#[test]
fn a_module_with_nothing_to_play_fails_and_is_never_recorded() {
    let c = drive("return { scenarios = {}, play = function() return true end }", &["rounds=2"], 1);
    let baseline = Baseline { rounds: 2, seed: 0, passed: BTreeMap::from([("a".into(), 2)]), hunted: Vec::new() };
    let j = judge(&plan(Mode::Ratchet, 2), Some(&baseline), &c, 1.0, Path::new("sim.log"));
    assert_eq!(j.checks[0].status, Status::Failed);
    assert!(j.checks[0].detail.contains("the module lists no scenarios"), "{}", j.checks[0].detail);
    assert!(record(&plan(Mode::Ratchet, 2), Some(&baseline), &c, &j).is_err());
}

#[test]
fn a_metric_that_is_not_a_finite_number_is_the_rounds_error() {
    let c = drive(
        "return { scenarios = { 'a' }, play = function() return { passed = true, metrics = { x = 1 / 0 } } end }",
        &["rounds=1"],
        1,
    );
    assert_eq!(c.rounds[0].outcome, Outcome::Error);
    assert!(c.rounds[0].note.contains("want a finite number"), "{}", c.rounds[0].note);
}

#[test]
fn a_round_draws_the_same_whichever_worker_plays_it_and_whatever_came_before() {
    let module = r#"
        local Sim = { scenarios = { "a", "b", "c", "d" } }
        function Sim.play(scenario, round)
            local draws = {}
            for i = 1, 5 do draws[i] = ZombRand(1000000) end
            return { passed = true, fingerprint = table.concat(draws, ",") }
        end
        return Sim
    "#;
    let fingerprints = |c: &Collected| -> BTreeMap<(String, u64), String> {
        c.rounds.iter().map(|r| ((r.scenario.clone(), r.round), r.fingerprint.clone().unwrap())).collect()
    };
    let one = drive(module, &["rounds=5"], 1);
    let three = drive(module, &["rounds=5"], 3);
    assert_eq!(one.rounds.len(), 20);
    assert_eq!(fingerprints(&one), fingerprints(&three));
    // Round 3 of `c` alone draws what it drew among the others.
    let alone = drive(module, &["only=c", "first=3", "rounds=1"], 1);
    assert_eq!(alone.rounds.len(), 1);
    assert_eq!(alone.rounds[0].fingerprint, fingerprints(&one).get(&("c".to_string(), 3)).cloned());
    // However the three shared the rounds out, each round was played once.
    assert_eq!(three.rounds.len(), 20);
}

#[test]
fn what_play_returns_is_read_as_its_outcome_fingerprint_metrics_and_note() {
    let module = r#"
        local Sim = { scenarios = { "true", "false", "table", "nothing", "raises", "bad metric", { name = "entry", n = 7 } } }
        function Sim.play(s, round)
            if s == "true" then return true end
            if s == "false" then return false end
            if s == "table" then
                return { passed = true, fingerprint = 3.5, metrics = { kills = 2, bitten = false }, note = "a\ttab\nand %" }
            end
            if s == "nothing" then return end
            if s == "raises" then error("no zombie here") end
            if s == "bad metric" then return { passed = true, metrics = { kills = "two" } } end
            return { passed = s.n == 7 }
        end
        return Sim
    "#;
    let c = drive(module, &["rounds=1"], 1);
    let by: HashMap<&str, &Round> = c.rounds.iter().map(|r| (r.scenario.as_str(), r)).collect();
    assert_eq!(c.scenarios, ["true", "false", "table", "nothing", "raises", "bad metric", "entry"]);
    assert_eq!(by["true"].outcome, Outcome::Pass);
    assert_eq!(by["false"].outcome, Outcome::Fail);
    let table = by["table"];
    assert_eq!(table.outcome, Outcome::Pass);
    assert_eq!(table.fingerprint.as_deref(), Some("3.5"));
    assert_eq!(table.metrics, BTreeMap::from([("bitten".to_string(), 0.0), ("kills".to_string(), 2.0)]));
    assert_eq!(table.note, "a\ttab\nand %");
    assert_eq!(by["nothing"].outcome, Outcome::Error);
    assert!(by["nothing"].note.contains("returned nothing"), "{}", by["nothing"].note);
    assert_eq!(by["raises"].outcome, Outcome::Error);
    assert!(by["raises"].note.contains("no zombie here"), "{}", by["raises"].note);
    assert_eq!(by["bad metric"].outcome, Outcome::Error);
    assert!(by["bad metric"].note.contains("metric kills"), "{}", by["bad metric"].note);
    assert_eq!(by["entry"].outcome, Outcome::Pass, "a table scenario is handed to play as it is");
    assert!(c.malformed.is_empty(), "{:?}", c.malformed);
}

#[test]
fn a_module_that_is_not_a_simulation_stops_its_workers_with_why() {
    let c = drive("return { scenarios = {} }", &["rounds=1"], 1);
    assert_eq!(c.workers[0].status, "error");
    assert!(c.workers[0].error.contains("must return a table with `scenarios`"), "{}", c.workers[0].error);
    let c = drive("return { scenarios = { 'a', 'a' }, play = function() return true end }", &["rounds=1"], 1);
    assert!(c.workers[0].error.contains("two scenarios are named a"), "{}", c.workers[0].error);
}

#[test]
fn a_field_survives_its_escapes() {
    for text in ["plain", "tab\there", "line\nbreak\r", "100%", "%25 already", "%", "%0", "a%09b"] {
        assert_eq!(unescape(&escape(text)), text);
        assert!(!escape(text).contains(['\t', '\n', '\r']));
    }
}

fn round(scenario: &str, round: u64, outcome: Outcome) -> Round {
    Round {
        scenario: scenario.into(),
        round,
        outcome,
        seed: 0,
        ms: 1.0,
        fingerprint: Some(format!("{scenario}{round}")),
        metrics: BTreeMap::new(),
        note: String::new(),
        worker: 0,
    }
}

fn plan(mode: Mode, rounds: u64) -> Plan {
    Plan { mode, first: 0, rounds, seed: 0, only: None, extra: Vec::new(), settings: Vec::new() }
}

fn collected(rounds: Vec<Round>, work: usize) -> Collected {
    let mut scenarios: Vec<String> = Vec::new();
    for r in &rounds {
        if !scenarios.contains(&r.scenario) {
            scenarios.push(r.scenario.clone());
        }
    }
    Collected {
        scenarios,
        work: BTreeMap::from([(0, work)]),
        done: BTreeMap::from([(0, rounds.len())]),
        rounds,
        workers: vec![WorkerEnd { index: 0, status: "ok".into(), instructions: 1, wall_ms: 1, error: String::new() }],
        ..Default::default()
    }
}

#[test]
fn a_round_played_twice_or_not_at_all_fails_the_workers_check() {
    let log = Path::new("sim.log");
    let c = collected(vec![round("a", 0, Outcome::Pass), round("a", 0, Outcome::Pass)], 2);
    let j = judge(&plan(Mode::Every, 2), None, &c, 1.0, log);
    assert_eq!(j.checks[0].status, Status::Failed);
    assert!(j.checks[0].detail.contains("a round 0 was played twice"), "{}", j.checks[0].detail);
    assert!(!j.complete);

    let c = collected(vec![round("a", 0, Outcome::Pass)], 2);
    let j = judge(&plan(Mode::Every, 2), None, &c, 1.0, log);
    assert!(j.checks[0].detail.contains("1 of 2 rounds were played"), "{}", j.checks[0].detail);
    let a = j.checks.iter().find(|c| c.name == "a").unwrap();
    assert_eq!(a.status, Status::Failed, "a scenario short of its rounds never passes");
    assert!(record(&plan(Mode::Ratchet, 2), None, &c, &j).is_err(), "an incomplete run is never recorded");
}

#[test]
fn the_ratchet_holds_each_scenario_to_its_record() {
    let log = Path::new("sim.log");
    let baseline = Baseline {
        rounds: 3,
        seed: 0,
        passed: BTreeMap::from([("a".into(), 2), ("b".into(), 2), ("gone".into(), 3)]),
        hunted: vec![
            Hunted { scenario: "a".into(), round: 7, passed: true },
            Hunted { scenario: "b".into(), round: 9, passed: false },
        ],
    };
    let mut rounds = vec![
        round("a", 0, Outcome::Pass),
        round("a", 1, Outcome::Fail),
        round("a", 2, Outcome::Fail),
        round("b", 0, Outcome::Pass),
        round("b", 1, Outcome::Pass),
        round("b", 2, Outcome::Pass),
        round("a", 7, Outcome::Fail),
        round("b", 9, Outcome::Pass),
    ];
    rounds[2].note = "x".into();
    let c = collected(rounds, 8);
    let mut p = plan(Mode::Ratchet, 3);
    p.extra = vec![RoundId { scenario: "a".into(), round: 7 }, RoundId { scenario: "b".into(), round: 9 }];
    let j = judge(&p, Some(&baseline), &c, 1.0, log);
    let by: HashMap<&str, &Check> = j.checks.iter().map(|c| (c.name.as_str(), c)).collect();
    assert_eq!(by["a"].status, Status::Failed, "{}", by["a"].detail);
    assert!(by["a"].detail.starts_with("1/3 passed, recorded 2"), "{}", by["a"].detail);
    assert_eq!(by["b"].status, Status::Passed);
    assert!(by["b"].detail.contains("above the record"), "{}", by["b"].detail);
    assert_eq!(by["hunted rounds"].status, Status::Failed);
    assert!(by["hunted rounds"].detail.contains("lost again, recorded as passed: a round 7"));
    assert!(by["hunted rounds"].detail.contains("now passed (`stagehand sim --record` keeps it): b round 9"));
    assert_eq!(by["baseline"].status, Status::Failed);
    assert!(by["baseline"].detail.contains("gone"));
    // Recording takes what was measured, drops what the module no longer has, and marks the hunted rounds.
    let (next, changes) = record(&p, Some(&baseline), &c, &j).unwrap();
    assert_eq!(next.passed, BTreeMap::from([("a".into(), 1), ("b".into(), 3)]));
    assert_eq!(
        next.hunted,
        vec![
            Hunted { scenario: "a".into(), round: 7, passed: false },
            Hunted { scenario: "b".into(), round: 9, passed: true },
        ]
    );
    assert!(changes.iter().any(|c| c == "a: 2 -> 1 (lowered)"), "{changes:?}");
    assert!(changes.iter().any(|c| c.contains("gone: no longer in the module")), "{changes:?}");
}

#[test]
fn a_baseline_reads_back_as_it_was_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/baseline.toml");
    let baseline = Baseline {
        rounds: 10,
        seed: 0,
        passed: BTreeMap::from([("plain".into(), 9), ("with space".into(), 10), ("dotted.name \"q\"".into(), 1)]),
        hunted: vec![Hunted { scenario: "with space".into(), round: 12, passed: false }],
    };
    baseline.write(&path).unwrap();
    assert_eq!(Baseline::read(&path).unwrap(), Some(baseline));
    assert!(std::fs::read_to_string(&path).unwrap().starts_with("# The simulation's record"));
    assert_eq!(Baseline::read(&dir.path().join("none.toml")).unwrap(), None);
}

#[test]
fn a_plan_follows_what_was_asked() {
    let section: SimSection = toml::from_str("module = \"Sim\"\nrounds = 4\nseed = 3\n").unwrap();
    let options = |f: &dyn Fn(&mut Options)| {
        let mut o = Options {
            root: PathBuf::new(),
            evidence: None,
            only: None,
            rounds: None,
            first: None,
            hunt: None,
            seed: None,
            set: Vec::new(),
            record: false,
            compare: None,
            workers: None,
            game: None,
            instructions: None,
            wait: Wait::No,
            deadline: None,
        };
        f(&mut o);
        o
    };
    let baseline = Baseline {
        rounds: 6,
        seed: 3,
        passed: BTreeMap::new(),
        hunted: vec![
            Hunted { scenario: "x".into(), round: 9, passed: false },
            Hunted { scenario: "y".into(), round: 8, passed: true },
        ],
    };
    let p = Plan::new(&section, Some(&baseline), &options(&|_| {})).unwrap();
    assert_eq!((p.mode, p.first, p.rounds, p.seed, p.extra.len()), (Mode::Ratchet, 0, 6, 3, 2));
    let p = Plan::new(&section, None, &options(&|_| {})).unwrap();
    assert_eq!((p.mode, p.rounds), (Mode::Ratchet, 4), "the section's rounds until a baseline records some");
    let p = Plan::new(&section, Some(&baseline), &options(&|o| o.only = Some("x".into()))).unwrap();
    assert_eq!(p.extra, vec![RoundId { scenario: "x".into(), round: 9 }]);
    let p = Plan::new(&section, Some(&baseline), &options(&|o| o.hunt = Some(5))).unwrap();
    assert_eq!((p.mode, p.first, p.rounds, p.extra.len()), (Mode::Hunt, 6, 5, 0));
    for every in [
        options(&|o| o.rounds = Some(2)),
        options(&|o| o.first = Some(1)),
        options(&|o| o.seed = Some(4)),
        options(&|o| o.set = vec![("k".into(), "v".into())]),
    ] {
        let p = Plan::new(&section, Some(&baseline), &every).unwrap();
        assert_eq!((p.mode, p.extra.len()), (Mode::Every, 0));
    }
    assert!(Plan::new(&section, Some(&baseline), &options(&|o| o.rounds = Some(0))).is_err());
    assert!(Plan::new(&section, Some(&baseline), &options(&|o| o.first = Some(MAX_ROUND))).is_err());
    // --record keeps the record of plain runs: a new number of rounds over every scenario, but not another seed.
    assert!(
        Plan::new(
            &section,
            Some(&baseline),
            &options(&|o| {
                o.rounds = Some(8);
                o.record = true
            })
        )
        .is_ok()
    );
    assert!(
        Plan::new(
            &section,
            Some(&baseline),
            &options(&|o| {
                o.seed = Some(9);
                o.record = true
            })
        )
        .is_err()
    );
    let only_new_rounds = options(&|o| {
        o.rounds = Some(8);
        o.only = Some("x".into());
        o.record = true;
    });
    assert!(Plan::new(&section, Some(&baseline), &only_new_rounds).is_err());
    assert_eq!(
        Plan::new(&section, Some(&baseline), &options(&|o| o.set = vec![("k".into(), "a=b".into())]))
            .unwrap()
            .args("Sim"),
        ["module=Sim", "first=0", "rounds=6", "seed=3", "set=k=a=b"]
    );
}

#[test]
fn every_round_both_runs_played_is_compared() {
    let log = Path::new("sim.log");
    let record = |rounds: Vec<Round>| SimRecord {
        module: "Sim".into(),
        environment: Environment::Kahlua2,
        environment_detail: String::new(),
        plan: plan(Mode::Every, 2),
        workers: Vec::new(),
        scenarios: Vec::new(),
        rounds,
    };
    let a = record(vec![round("a", 0, Outcome::Pass), round("a", 1, Outcome::Pass), round("b", 0, Outcome::Fail)]);
    let same = record(vec![round("b", 0, Outcome::Fail), round("a", 1, Outcome::Pass), round("a", 0, Outcome::Pass)]);
    assert_eq!(compare(&a, &same, log).status, Status::Passed);
    let mut other = same.clone();
    other.rounds[1].fingerprint = Some("changed".into());
    other.rounds[0].metrics.insert("kills".into(), 3.0);
    let c = compare(&a, &other, log);
    assert_eq!(c.status, Status::Failed);
    assert!(c.detail.contains("a (first at round 1: fingerprint a1 against changed)"), "{}", c.detail);
    assert!(c.detail.contains("b (first at round 0: kills none against 3)"), "{}", c.detail);
    let elsewhere = record(vec![round("z", 0, Outcome::Pass)]);
    assert_eq!(compare(&a, &elsewhere, log).status, Status::Failed, "nothing in common is no match");
}

#[test]
fn a_round_that_raised_fails_its_scenario_whatever_the_record() {
    let log = Path::new("sim.log");
    let mut raised = round("a", 1, Outcome::Error);
    raised.note = "attempt to index nil".into();
    let c = collected(vec![round("a", 0, Outcome::Pass), raised], 2);
    let baseline = Baseline { rounds: 2, seed: 0, passed: BTreeMap::from([("a".into(), 0)]), hunted: Vec::new() };
    let j = judge(&plan(Mode::Ratchet, 2), Some(&baseline), &c, 1.0, log);
    let a = j.checks.iter().find(|c| c.name == "a").unwrap();
    assert_eq!(a.status, Status::Failed);
    assert!(a.detail.contains("round 1 raised: attempt to index nil"), "{}", a.detail);
}

#[test]
fn a_first_record_from_a_hunt_keeps_the_rounds_it_hunted_past() {
    let mut p = plan(Mode::Hunt, 100);
    p.first = 10;
    let c = collected(vec![round("a", 10, Outcome::Fail)], 1);
    let j = judge(&p, None, &c, 1.0, Path::new("sim.log"));
    let (next, _) = record(&p, None, &c, &j).unwrap();
    assert_eq!((next.rounds, next.hunted.len()), (10, 1));
}

#[test]
fn a_record_under_another_seed_holds_other_rounds_and_is_dropped() {
    let baseline = Baseline {
        rounds: 1,
        seed: 3,
        passed: BTreeMap::from([("a".into(), 0)]),
        hunted: vec![Hunted { scenario: "a".into(), round: 5, passed: false }],
    };
    let c = collected(vec![round("a", 0, Outcome::Pass)], 1);
    let p = plan(Mode::Every, 1);
    let j = judge(&p, Some(&baseline), &c, 1.0, Path::new("sim.log"));
    let (next, changes) = record(&p, Some(&baseline), &c, &j).unwrap();
    assert_eq!((next.seed, next.passed.get("a").copied(), next.hunted.len()), (0, Some(1), 0));
    assert!(changes[0].starts_with("seed 3 -> 0"), "{changes:?}");
    // And a plain run under the project's seed is not held to it.
    let section: SimSection = toml::from_str("module = \"Sim\"\n").unwrap();
    let o = Options {
        root: PathBuf::new(),
        evidence: None,
        only: None,
        rounds: None,
        first: None,
        hunt: None,
        seed: None,
        set: Vec::new(),
        record: false,
        compare: None,
        workers: None,
        game: None,
        instructions: None,
        wait: Wait::No,
        deadline: None,
    };
    assert_eq!(Plan::new(&section, Some(&baseline), &o).unwrap().mode, Mode::Every);
}
