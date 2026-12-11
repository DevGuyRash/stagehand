//! The real fixture console protocol and session writer feed the public replay reader.
use serde_json::Value;
use stagehand::replay::{Better, Metric, ReplaySection};
use stagehand::session::events::{EventLog, Said, fields, parse};

#[test]
fn fixture_events_keep_their_own_clock_and_set_aside_windows_that_cannot_be_judged() {
    let dir = tempfile::tempdir().unwrap();
    let log = EventLog::create(&dir.path().join("events.jsonl")).unwrap();
    let emit = |line| {
        let Some(Said::Event { kind, text }) = parse(line) else { panic!("expected fixture event") };
        log.emit("server", &kind, Value::Object(fields(&text)));
    };
    let config = ReplaySection {
        snapshot: "sample".into(),
        outcome: "observed".into(),
        metrics: [
            ("remaining".into(), Metric { better: Better::Higher, tolerance: 0.0 }),
            ("hit".into(), Metric { better: Better::Lower, tolerance: 0.0 }),
        ]
        .into(),
    };
    // The game's own clock in fractions of a millisecond, and an outcome the fixture wrote as a Lua boolean.
    emit("[STAGEHAND] EV sample id=7 clock_ms=500.5 level=18");
    emit("[STAGEHAND] EV observed id=7 clock_ms=850 remaining=10 hit=true");
    let capture = config.read(dir.path()).unwrap();
    let first = &capture.snapshots[0];
    assert_eq!(first.name, "server/7");
    assert_eq!(first.state["level"].as_f64(), Some(18.0));
    let end = first.outcome.as_ref().unwrap();
    assert_eq!(end.end_ms - first.start_ms, 349.5);
    assert_eq!((end.metrics["remaining"], end.metrics["hit"]), (10.0, 1.0));
    assert!(capture.aside.is_empty());
    // An outcome with no snapshot, and a second outcome for window 7: both set aside, nothing else lost.
    emit("[STAGEHAND] EV observed id=9 clock_ms=900 remaining=3 hit=false");
    emit("[STAGEHAND] EV observed id=7 clock_ms=900 remaining=9 hit=false");
    // And an id its source used for two snapshots.
    emit("[STAGEHAND] EV sample id=11 clock_ms=1000 level=2");
    emit("[STAGEHAND] EV sample id=11 clock_ms=1100 level=3");
    let capture = config.read(dir.path()).unwrap();
    assert!(capture.snapshots.is_empty());
    let aside: Vec<(String, String)> = capture.aside.into_iter().map(|a| (a.name, a.reason)).collect();
    assert_eq!(
        aside,
        [
            ("server/7".to_string(), "2 outcomes (lines 2, 4)".to_string()),
            ("server/9".to_string(), "an outcome (line 3) whose snapshot was never seen".to_string()),
            ("server/11".to_string(), "its source used the id for 2 snapshots (lines 5, 6)".to_string()),
        ]
    );
}

#[test]
fn replay_snapshots_keep_the_exact_dice_strings_from_both_documented_routes() {
    let dir = tempfile::tempdir().unwrap();
    let log = EventLog::create(&dir.path().join("events.jsonl")).unwrap();
    let emit = |line: &str| {
        let (kind, fields) = match parse(line).unwrap() {
            Said::Event { kind, text } => (kind, fields(&text)),
            Said::Observation { kind, fields } => (kind, fields),
            other => panic!("expected a fixture event, got {other:?}"),
        };
        log.emit("client0", &kind, Value::Object(fields));
    };
    let dice = ["8350989633451404264", "8350989633451404265", "18446744073709551615"];
    for (i, seed) in dice.iter().enumerate() {
        let seq = i + 1;
        emit(&format!(
            "[STAGEHAND] OBS {seq} 0 0 start id=s:typed-{seq} clock_ms=100 dice=s:{seed} requested_tick=5 achieved_tick=1.25"
        ));
        emit(&format!(
            "[STAGEHAND] EV start id=prefixed-{seq} clock_ms=100 dice=u64:{seed} requested_tick=5 achieved_tick=1.25"
        ));
        for route in ["typed", "prefixed"] {
            emit(&format!("[STAGEHAND] EV end id={route}-{seq} clock_ms=200 ok=true"));
        }
    }
    let replay = ReplaySection {
        snapshot: "start".into(),
        outcome: "end".into(),
        metrics: [("ok".into(), Metric { better: Better::Higher, tolerance: 0.0 })].into(),
    };
    let capture = replay.read(dir.path()).unwrap();
    assert!(capture.aside.is_empty());
    assert_eq!(capture.snapshots.len(), 2 * dice.len());
    let (pairs, remainder) = capture.snapshots.as_chunks::<2>();
    assert!(remainder.is_empty());
    for (pair, seed) in pairs.iter().zip(dice) {
        assert_eq!(pair[0].state["dice"].as_str(), Some(seed));
        assert_eq!(pair[1].state["dice"].as_str().and_then(|s| s.strip_prefix("u64:")), Some(seed));
        for snapshot in pair {
            assert!(snapshot.outcome.is_some());
            assert_eq!(snapshot.state["requested_tick"].as_f64(), Some(5.0));
            assert_eq!(snapshot.state["achieved_tick"].as_f64(), Some(1.25));
        }
    }
}
