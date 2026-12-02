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

#[test]
fn the_mean_prediction_reports_the_pooled_training_mean_for_either_sampling_unit() {
    use stagehand::calibrate::{SamplingUnit, judge};

    let run = |name: &str, values: &[f64]| {
        Run::measure(name.into(), name.as_bytes(), |_| {
            Ok(values
                .iter()
                .map(|&value| Reading { kind: "rate".into(), location: "sample".into(), value: Value::Used(value) })
                .collect())
        })
        .unwrap()
    };
    let a = run("a", &[1.0]);
    let b = run("b", &[3.0; 3]);
    let held = run("held", &[5.0; 8]);
    let sessions = BTreeMap::from([("rate".into(), (Statistic::Mean, SamplingUnit::Run))]);
    let row = &judge(&[&a, &b], &held, &sessions, 0.01).unwrap()[0];
    // The module's average is (1 + 3 + 3 + 3) / 4 = 2.5. The highest of three session ranks gives 2/3.
    assert_eq!(row.prediction.unwrap().min, 2.5);
    assert_eq!(row.chance, Some(2.0 / 3.0));
    assert_eq!(row.verdict, Verdict::Undecided);
    let independent = BTreeMap::from([("rate".into(), (Statistic::Mean, SamplingUnit::Reading))]);
    let row = &judge(&[&a, &b], &held, &independent, 0.01).unwrap()[0];
    assert_eq!(row.prediction.unwrap().min, 2.5);
}

#[test]
fn continuous_heldout_means_use_variance_when_deals_cannot_resolve_the_level() {
    use stagehand::calibrate::{SamplingUnit, judge};

    let sample = |name: &str, groups: [(f64, usize); 3]| {
        Run::measure(name.into(), name.as_bytes(), |_| {
            Ok(groups
                .into_iter()
                .flat_map(|(v, n)| {
                    (0..n).map(move |_| Reading {
                        kind: "score".into(),
                        location: "sample".into(),
                        value: Value::Used(v),
                    })
                })
                .collect())
        })
        .unwrap()
    };
    let trained = sample("a", [(0.0, 900), (0.5, 200), (1.0, 100)]);
    let held = sample("b", [(0.0, 100), (0.5, 200), (1.0, 900)]);
    let kinds = BTreeMap::from([("score".into(), (Statistic::Mean, SamplingUnit::Reading))]);
    let r = &judge(&[&trained], &held, &kinds, 1e-6).unwrap()[0];
    // The pool has mean 1/2 and variance 5/24. The held mean is 5/6.
    // The largest possible held mean is 11/12 (the 1,000 ones and 200 halves).
    let exponent = |gap: f64| 2.0_f64.ln() - 1200.0 * gap.powi(2) / (2.0 * (5.0 / 24.0 + gap / 3.0));
    assert!((r.chance.unwrap().ln() - exponent(1.0 / 3.0)).abs() < 1e-8, "{r:?}");
    assert!((r.chance_floor.unwrap().ln() - exponent(5.0 / 12.0)).abs() < 1e-8, "{r:?}");
    assert!(r.resampling_seed.is_none());
    assert_eq!(r.verdict, Verdict::Outside);
}

#[test]
fn rust_extractors_can_write_the_full_companion_report() {
    use stagehand::calibrate::write_aside_report;

    let run = Run::measure("custom".into(), b"input", |_| {
        Ok((1..=11)
            .map(|i| Reading {
                kind: "rate".into(),
                location: format!("packet {i}"),
                value: Value::Unreadable(format!("reason {i}")),
            })
            .collect())
    })
    .unwrap();
    let kinds = BTreeMap::from([("rate".into(), Statistic::Mean)]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("evidence/aside.jsonl");
    write_aside_report(&path, &[run], &kinds).unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    assert_eq!(text.lines().count(), 11);
    let last: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!(
        last,
        serde_json::json!({"run":"custom","kind":"rate","at":"packet 11","value":null,"reason":"reason 11"})
    );
}
