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
