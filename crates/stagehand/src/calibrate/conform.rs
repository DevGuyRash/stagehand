//! Whether runs a model was not made from fall where it said, kind by kind: against the mod's own predictions
//! ([`compare`]), or against the readings of the other runs, with the chance that the same game would differ as much
//! ([`judge`]).
use super::{Run, Value, independent, mean};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The chance of a false `outside` that one judgment allows over all its tests: each test is held to its share.
pub const LEVEL: f64 = 0.01;

/// How many deals as far apart as the runs end a permutation test early: its chance is then well enough known.
const ENOUGH: usize = 10;

#[derive(Default, Copy, Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Statistic {
    /// The spread: whether a run's readings stay within the range (how long something takes, how far it goes).
    #[default]
    Range,
    /// The mean: whether a run's average holds (how often an outcome happens, with readings of 1 and 0).
    Mean,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// What the run showed is what the prediction allows (by chance, for a judgment against other runs).
    Consistent,
    /// The run fell beyond the prediction (by more than chance explains, for a judgment against other runs).
    Outside,
    /// No run with as many readings could have been outside: too few readings, on one side or the other.
    Undecided,
    /// The training runs have no reading of this kind that counts.
    NoPrediction,
    /// The held-out run has no reading of this kind with a number.
    NoObservation,
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub holdout: String,
    pub kind: String,
    pub statistic: Statistic,
    /// The held-out run's readings that count, those it set aside, and those without a number.
    pub n: usize,
    pub aside: usize,
    pub unreadable: usize,
    /// The training runs' readings that count, which the prediction rests on.
    pub trained_on: usize,
    pub prediction: Option<Range>,
    pub observation: Option<Range>,
    /// How far the observation's least lies under the prediction's least (0 when it does not), when both exist.
    pub under: Option<f64>,
    /// How far the observation's greatest lies over the prediction's greatest (0 when it does not), when both exist.
    pub over: Option<f64>,
    /// For the range: how many of the held-out readings that count lie beyond the predicted range.
    pub beyond: Option<usize>,
    /// For a judgment against other runs: the chance that a run of the same game differs at least this much.
    pub chance: Option<f64>,
    /// For a judgment against other runs: the chance that a run of the same game sets aside at least as many.
    pub aside_chance: Option<f64>,
    pub verdict: Verdict,
}

impl Comparison {
    /// The model was wrong about something the held-out run showed, or had no reading of it. A kind the run did
    /// not show, or showed too little of to tell, is no evidence either way.
    pub fn fails(&self) -> bool {
        matches!(self.verdict, Verdict::Outside | Verdict::NoPrediction)
    }
}

/// A run's readings of one kind: the numbers that count, how many were set aside, how many had no number.
struct Counts {
    used: Vec<f64>,
    aside: usize,
    unreadable: usize,
}

fn counts<'a>(runs: impl IntoIterator<Item = &'a Run>, kind: &str) -> Counts {
    let mut c = Counts { used: Vec::new(), aside: 0, unreadable: 0 };
    for run in runs {
        for r in run.readings().iter().filter(|r| r.kind == kind) {
            match r.value {
                Value::Used(v) => c.used.push(v),
                Value::SetAside(..) => c.aside += 1,
                Value::Unreadable(_) => c.unreadable += 1,
            }
        }
    }
    c
}

fn observe(values: &[f64], statistic: Statistic) -> Option<Range> {
    if values.is_empty() {
        return None;
    }
    Some(match statistic {
        Statistic::Range => Range {
            min: values.iter().copied().fold(f64::INFINITY, f64::min),
            max: values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        },
        Statistic::Mean => {
            let m = mean(values);
            Range { min: m, max: m }
        }
    })
}

fn beyond(values: &[f64], p: Range) -> usize {
    values.iter().filter(|&&x| x < p.min || x > p.max).count()
}

/// A row without its verdict and chances, which `compare` and `judge` settle each in their own way.
fn row(
    holdout: &Run,
    kind: &str,
    statistic: Statistic,
    held: &Counts,
    trained_on: usize,
    prediction: Option<Range>,
) -> Comparison {
    let observation = observe(&held.used, statistic);
    let both = prediction.zip(observation);
    Comparison {
        holdout: holdout.name.clone(),
        kind: kind.to_owned(),
        statistic,
        n: held.used.len(),
        aside: held.aside,
        unreadable: held.unreadable,
        trained_on,
        prediction,
        observation,
        under: both.map(|(p, o)| (p.min - o.min).max(0.0)),
        over: both.map(|(p, o)| (o.max - p.max).max(0.0)),
        beyond: match (statistic, prediction) {
            (Statistic::Range, Some(p)) if !held.used.is_empty() => Some(beyond(&held.used, p)),
            _ => None,
        },
        chance: None,
        aside_chance: None,
        verdict: Verdict::NoObservation,
    }
}

/// Judge a held-out run against the mod's own predictions: the predictor sees only the training runs and gives,
/// for each declared kind, the closed interval its readings that count (or, for the mean, their mean) must lie in.
/// A run is outside when anything it showed lies beyond it. Readings set aside are counted in the row, not held to
/// the interval: what a mod's model says of readings its own limits reject is the mod's to judge.
pub fn compare(
    training: &[&Run],
    holdout: &Run,
    kinds: &BTreeMap<String, Statistic>,
    mut predict: impl FnMut(&[&Run], &str, Statistic) -> Result<Option<Range>>,
) -> Result<Vec<Comparison>> {
    ensure!(!training.is_empty(), "conformance needs a separate training run");
    ensure!(!kinds.is_empty(), "no measurement kinds to compare");
    independent(training.iter().copied().chain([holdout]))?;
    let mut rows = Vec::new();
    for (kind, &statistic) in kinds {
        let prediction = predict(training, kind, statistic)?;
        if let Some(p) = prediction {
            ensure!(p.min.is_finite() && p.max.is_finite() && p.min <= p.max, "{kind}: invalid predicted interval");
        }
        let held = counts([holdout], kind);
        let trained_on = counts(training.iter().copied(), kind).used.len();
        let mut r = row(holdout, kind, statistic, &held, trained_on, prediction);
        r.verdict = match (prediction, r.observation) {
            (_, None) => Verdict::NoObservation,
            (None, _) => Verdict::NoPrediction,
            (Some(p), Some(o)) if o.min < p.min || o.max > p.max => Verdict::Outside,
            _ => Verdict::Consistent,
        };
        rows.push(r);
    }
    Ok(rows)
}

/// Judge a held-out run against the training runs, taking every reading of one kind, in every run, as drawn alike
/// from what the game does. Each row makes up to two tests, each held to `level`; share [`LEVEL`] over every test of
/// one judgment that can say outside (the second only for a kind whose readings can be set aside: in the CLI, a
/// measurement with limits):
/// - its readings that count, against those of the training runs: for the range, the chance that a run of the same
///   game puts at least as many beyond the training readings' least and greatest; for the mean, the chance that the
///   readings, dealt between the runs at random, part the two means at least as far;
/// - the share it set aside, against the training runs' share: the chance that a run of the same game sets aside
///   at least as many, so a game whose readings now all fall beyond a limit is caught.
///
/// A row is outside when either chance is under `level`, consistent when the first test could have said outside
/// and neither did, and undecided otherwise.
pub fn judge(
    training: &[&Run],
    holdout: &Run,
    kinds: &BTreeMap<String, Statistic>,
    level: f64,
) -> Result<Vec<Comparison>> {
    ensure!(!training.is_empty(), "conformance needs a separate training run");
    ensure!(!kinds.is_empty(), "no measurement kinds to compare");
    ensure!(level > 0.0 && level < 1.0, "invalid level {level}");
    independent(training.iter().copied().chain([holdout]))?;
    // The order the runs are named in changes nothing measured, so it changes nothing judged.
    let mut training = training.to_vec();
    training.sort_by_key(|r| r.name());
    let mut rows = Vec::new();
    for (kind, &statistic) in kinds {
        let train = counts(training.iter().copied(), kind);
        let held = counts([holdout], kind);
        let mut r = row(holdout, kind, statistic, &held, train.used.len(), observe(&train.used, statistic));
        let values = (!train.used.is_empty() && !held.used.is_empty()).then(|| match statistic {
            Statistic::Range => {
                let (m, k) = (train.used.len(), held.used.len());
                (range_chance(m, k, r.beyond.unwrap_or(0)), range_chance(m, k, k))
            }
            Statistic::Mean => mean_chance(&train.used, &held.used, level),
        });
        let numbered = (train.used.len() + train.aside, held.used.len() + held.aside);
        let aside =
            (numbered.0 > 0 && numbered.1 > 0).then(|| aside_chance(train.aside, numbered.0, held.aside, numbered.1));
        r.chance = values.map(|(c, _)| c);
        r.aside_chance = aside.map(|(c, _)| c);
        let under = |test: Option<(f64, f64)>| test.is_some_and(|(chance, _)| chance < level);
        r.verdict = if numbered.1 == 0 {
            Verdict::NoObservation
        } else if train.used.is_empty() {
            Verdict::NoPrediction
        } else if under(values) || under(aside) {
            Verdict::Outside
        } else if values.is_some_and(|(_, least)| least < level) {
            Verdict::Consistent
        } else {
            Verdict::Undecided
        };
        rows.push(r);
    }
    Ok(rows)
}

/// The chance that at least `beyond` of a run's `k` readings lie outside the range of `m` training readings, when
/// all `m + k` are drawn alike, so that every order of them is as likely. With `a` of the run's readings under the
/// least training reading and `b` over the greatest, the orders number C(m - 2 + k - a - b, k - a - b) of
/// C(m + k, k), the same for every split of `a + b = j`; so the chance of exactly `j` beyond is
/// (j + 1) C(m - 2 + k - j, k - j) / C(m + k, k). Readings that tie lie beyond less often than this says. One
/// training reading bounds nothing.
fn range_chance(m: usize, k: usize, beyond: usize) -> f64 {
    if beyond == 0 || m < 2 {
        return 1.0;
    }
    let (m, k) = (m as f64, k as f64);
    // c is C(m - 2 + k - j, k - j) / C(m + k, k), from j = 0, where it is m (m - 1) / ((m + k) (m + k - 1)).
    let mut c = m * (m - 1.0) / ((m + k) * (m + k - 1.0));
    let next = |c: f64, j: f64| c * (k - j) / (m - 2.0 + k - j);
    for j in 0..beyond {
        c = next(c, j as f64);
    }
    let mut tail = 0.0;
    for j in beyond..=k as usize {
        tail += (j + 1) as f64 * c;
        c = next(c, j as f64);
    }
    tail.min(1.0)
}

/// The chances of `s` marked items among `r` drawn from `n`, of which `marked` are marked, for `s` from the least
/// that can be drawn: each from its neighbour, P(s + 1) / P(s) = (marked - s)(r - s) / ((s + 1)(n - marked - r + s + 1)).
fn hypergeometric(n: usize, marked: usize, r: usize) -> (usize, Vec<f64>) {
    let least = r.saturating_sub(n - marked);
    let most = r.min(marked);
    let mut logs = vec![0.0];
    for s in least..most {
        // From the least on, n - marked + s is at least r.
        let ratio = ((marked - s) as f64 * (r - s) as f64) / ((s + 1) as f64 * (n - marked + s + 1 - r) as f64);
        logs.push(logs[logs.len() - 1] + ratio.ln());
    }
    let top = logs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let weights: Vec<f64> = logs.iter().map(|l| (l - top).exp()).collect();
    let total: f64 = weights.iter().sum();
    (least, weights.into_iter().map(|w| w / total).collect())
}

/// The chance that a run of `held_n` numbered readings sets aside at least `held_aside` of them, when the training
/// runs set aside `train_aside` of `train_n`, all drawn alike; and the least chance the test could give.
fn aside_chance(train_aside: usize, train_n: usize, held_aside: usize, held_n: usize) -> (f64, f64) {
    let (least, p) = hypergeometric(train_n + held_n, train_aside + held_aside, held_n);
    let tail = |from: usize| p.iter().skip(from.saturating_sub(least)).sum::<f64>().min(1.0);
    (tail(held_aside), tail(least + p.len() - 1))
}

/// The chance that the readings of both sides, dealt between them at random with each side keeping its count, put
/// the two means at least as far apart as they are, and the least chance the test could give a held-out run of as
/// many readings. Readings of 1 and 0 are counted exactly; any others by seeded deals (the same deals every time, so
/// a judgment repeats exactly), enough to resolve `level`, ending once enough deals came as far apart.
fn mean_chance(train: &[f64], held: &[f64], level: f64) -> (f64, f64) {
    let (m, k) = (train.len(), held.len());
    let n = m + k;
    // Dealing the smaller side is enough: the parting of the means is the same either way.
    let (drawn, rest) = (m.min(k), m.max(k));
    let apart = |sum: f64, total: f64| (sum / drawn as f64 - (total - sum) / rest as f64).abs();
    // A deal as far apart as the runs counts, within rounding of the two ways the means are summed.
    let as_far = |d: f64, from: f64| d >= from * (1.0 - 1e-9);
    if train.iter().chain(held).all(|&x| x == 0.0 || x == 1.0) {
        let trained = train.iter().filter(|&&x| x == 1.0).count();
        // The chance for a held-out run with `ones` of its readings 1, against these training readings.
        let exact = |ones: usize| {
            let parted = (ones as f64 / k as f64 - trained as f64 / m as f64).abs();
            if parted == 0.0 {
                // Every deal parts the means at least as far as none: that chance is 1, whatever a sum rounds to.
                return 1.0;
            }
            let total = trained + ones;
            let (least, p) = hypergeometric(n, total, drawn);
            p.iter()
                .enumerate()
                .filter(|&(i, _)| as_far(apart((least + i) as f64, total as f64), parted))
                .map(|(_, q)| q)
                .sum::<f64>()
                .min(1.0)
        };
        let ones = held.iter().filter(|&&x| x == 1.0).count();
        // A run of k readings parts furthest from the training runs at all 0 or all 1.
        return (exact(ones), exact(0).min(exact(k)));
    }
    // A run of k readings beyond all the training readings is dealt as far only by its own deal of C(n, drawn), and
    // by its mirror as well when both sides hold as many.
    let least =
        if m == k { 2.0 } else { 1.0 } * (-(1..=drawn).map(|i| ((rest + i) as f64 / i as f64).ln()).sum::<f64>()).exp();
    let parted = (mean(held) - mean(train)).abs();
    if parted == 0.0 {
        return (1.0, least);
    }
    let mut pool: Vec<f64> = train.iter().chain(held).copied().collect();
    let total: f64 = pool.iter().sum();
    let deals = ((10.0 / level).ceil() as usize).max(9_999);
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move || {
        // splitmix64
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let mut far = 0usize;
    for dealt in 1..=deals {
        let mut sum = 0.0;
        for i in 0..drawn {
            let j = i + (random() % (n - i) as u64) as usize;
            pool.swap(i, j);
            sum += pool[i];
        }
        far += usize::from(as_far(apart(sum, total), parted));
        if far == ENOUGH {
            // Stopped once the chance is clearly not small (Besag and Clifford's sequential test).
            return (far as f64 / dealt as f64, least);
        }
    }
    ((far + 1) as f64 / (deals + 1) as f64, least)
}

#[cfg(test)]
mod tests {
    use super::{aside_chance, hypergeometric, mean_chance, range_chance};

    #[test]
    fn the_range_chance_matches_counting_every_order_by_hand() {
        // One new reading lies outside m others with chance 2 / (m + 1).
        assert!((range_chance(3, 1, 1) - 0.5).abs() < 1e-15);
        assert!((range_chance(20, 1, 1) - 2.0 / 21.0).abs() < 1e-15);
        // All k beyond: (k + 1) orders of C(m + k, k), the k split between the two ends.
        assert!((range_chance(20, 4, 4) - 5.0 / 10626.0).abs() < 1e-18);
        // m = 2, k = 2: in the six orders TTHH, THTH, THHT, HTTH, HTHT and HHTT the run's two readings lie beyond
        // the training pair 2, 1, 0, 2, 1 and 2 times: at least one in 5 of 6, both in 3 of 6.
        assert!((range_chance(2, 2, 1) - 5.0 / 6.0).abs() < 1e-15);
        assert!((range_chance(2, 2, 2) - 0.5).abs() < 1e-15);
        assert_eq!(range_chance(1, 5, 5), 1.0);
        assert_eq!(range_chance(9, 5, 0), 1.0);
    }

    #[test]
    fn exact_chances_match_hand_counts() {
        // 2 marked of 5, 2 drawn: C(3, 2), 2 C(3, 1) and C(2, 2) of C(5, 2) = 10 ways.
        let (least, p) = hypergeometric(5, 2, 2);
        assert_eq!(least, 0);
        for (got, want) in p.iter().zip([0.3, 0.6, 0.1]) {
            assert!((got - want).abs() < 1e-15, "{p:?}");
        }
        // 3 marked of 4, 2 drawn: at least one marked is drawn; C(3, 1) C(1, 1) and C(3, 2) of C(4, 2) = 6 ways.
        let (least, p) = hypergeometric(4, 3, 2);
        assert_eq!((least, p.len()), (1, 2));
        assert!((p[0] - 0.5).abs() < 1e-15 && (p[1] - 0.5).abs() < 1e-15, "{p:?}");
        // Training sets aside none of 20; the run all 4 of its 4: one way of C(24, 4) = 10626.
        let (chance, floor) = aside_chance(0, 20, 4, 4);
        assert!((chance - 1.0 / 10626.0).abs() < 1e-18 && (floor - chance).abs() < 1e-18);
        assert_eq!(aside_chance(3, 20, 0, 4).0, 1.0);
        // 1, 1 against 0, 0: of the C(4, 2) = 6 deals only the two that keep the sides apart part them as far.
        let (chance, floor) = mean_chance(&[0.0, 0.0], &[1.0, 1.0], 0.01);
        assert!((chance - 2.0 / 6.0).abs() < 1e-15 && (floor - 2.0 / 6.0).abs() < 1e-15);
        // A rate that never varies can still be judged: thirty readings of 1 against thirty, where thirty of 0 would
        // have parted as far only in the two deals that keep the sides apart, 2 / C(60, 30).
        let (chance, floor) = mean_chance(&[1.0; 30], &[1.0; 30], 0.01);
        assert_eq!(chance, 1.0);
        assert!((floor / (2.0 / 118_264_581_564_861_424.0) - 1.0).abs() < 1e-9, "{floor}");
        // Two readings against five, all apart: one deal of C(7, 2) = 21 sets the two beyond the five.
        assert!((mean_chance(&[1., 2., 3., 4., 5.], &[10., 11.], 0.01).1 - 1.0 / 21.0).abs() < 1e-15);
        // Distinct readings: the same two deals of six. The seeded deals stop at the tenth as far apart, so their
        // estimate of a third is rough.
        let (chance, floor) = mean_chance(&[1.5, 2.5], &[7.5, 8.5], 0.01);
        assert!((floor - 2.0 / 6.0).abs() < 1e-12, "{floor}");
        assert!(chance > 0.15 && chance < 0.7, "{chance}");
        assert_eq!(mean_chance(&[1.5, 2.5], &[2.5, 1.5], 0.01).0, 1.0);
    }
}
