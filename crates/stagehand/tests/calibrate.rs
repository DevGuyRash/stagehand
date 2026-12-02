//! A mod with its own Rust lab supplies both the trace reader and the model's prediction.
use stagehand::calibrate::{Range, Reading, Run, Statistic, Value, Verdict, compare, module};
use std::collections::BTreeMap;

#[test]
fn a_mod_can_measure_paired_events_and_judge_its_own_prediction() {
    let measure = |name: &str, log: &[u8]| {
        Run::measure(name.into(), log, |bytes| {
            let mut times = std::str::from_utf8(bytes)?.lines().map(str::parse::<u32>);
            let start = times.next().unwrap()?;
            let elapsed = start.abs_diff(times.next().unwrap()?);
            Ok(vec![
                Reading {
                    kind: "elapsed".into(),
                    location: "lines 1-2".into(),
                    value: Value::Used(f64::from(elapsed)),
                },
                Reading {
                    kind: "clock_origin".into(),
                    location: "line 1".into(),
                    value: Value::Used(f64::from(start)),
                },
            ])
        })
        .unwrap()
    };
    let training = measure("old", b"10\n18\n");
    let held = measure("new", b"30\n40\n");
    let kinds = BTreeMap::from([("elapsed".into(), Statistic::Range), ("unseen".into(), Statistic::Range)]);
    let training = [training];
    let shipped = module(&training, &kinds).unwrap();
    assert!(shipped.contains("elapsed") && !shipped.contains("clock_origin"));
    assert!(module(&training, &BTreeMap::from([("unseen".into(), Statistic::Range)])).is_err());
    let rows = compare(&[&training[0]], &held, &kinds, |other, kind, _| {
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].name(), "old");
        if kind != "elapsed" {
            return Ok(None);
        }
        let origin = &other[0].readings()[1];
        assert_eq!(origin.kind, "clock_origin");
        assert_eq!(origin.value, Value::Used(10.0));
        let Value::Used(center) = other[0].readings()[0].value else { unreachable!() };
        // The model allows two either way of what it saw: 8 becomes 6 to 10, and the new run's 10 is within.
        Ok(Some(Range { min: center - 2., max: center + 2. }))
    })
    .unwrap();
    assert_eq!(rows[0].observation.unwrap().max, 10.);
    assert_eq!((rows[0].verdict, rows[0].beyond, rows[0].chance), (Verdict::Consistent, Some(0), None));
    assert_eq!(rows[1].verdict, Verdict::NoObservation);
}
