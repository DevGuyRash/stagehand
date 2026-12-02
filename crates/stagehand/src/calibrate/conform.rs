//! Whether runs a model was not made from fall where it said, kind by kind: against the mod's own predictions
//! ([`compare`]), or against the readings of the other runs, with the chance that the same game would differ as much
//! ([`judge`]).
use super::{Run, Value, independent, mean};
use crate::resampling::{self, Random, WORK};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The chance of a false `outside` that one judgment allows over all its tests: each test is held to its share.
pub const LEVEL: f64 = 0.01;

/// Exchangeable units under the null that the held-out and training data come from the same process.
#[derive(Copy, Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SamplingUnit {
    /// Whole sessions are exchangeable, with arbitrary dependence among readings within a session.
    Run,
    /// Individual readings are independent draws from the same distribution, within and across sessions.
    Reading,
}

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
    /// The test had too few sampling units to resolve its share of the significance level.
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
    pub sampling: Option<SamplingUnit>,
    pub chance_floor: Option<f64>,
    pub aside_chance_floor: Option<f64>,
    pub resampling_seed: Option<u64>,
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
    /// The p-value for the observed difference against other runs, expressed as a conservative bound where needed.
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
#[derive(Default)]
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
        sampling: None,
        chance_floor: None,
        aside_chance_floor: None,
        resampling_seed: None,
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

/// Judge a held-out session using the expressly declared sampling unit for each kind.
/// Each test uses `level`. Share [`LEVEL`] among the tests of one judgment.
pub fn judge(
    training: &[&Run],
    holdout: &Run,
    kinds: &BTreeMap<String, (Statistic, SamplingUnit)>,
    level: f64,
) -> Result<Vec<Comparison>> {
    let runs: Vec<_> = training.iter().copied().chain([holdout]).collect();
    let mut rows = judge_folds(&runs, training.len()..runs.len(), kinds, level)?;
    Ok(rows.pop().expect("one holdout"))
}

pub(super) fn judge_folds(
    runs: &[&Run],
    folds: std::ops::Range<usize>,
    kinds: &BTreeMap<String, (Statistic, SamplingUnit)>,
    level: f64,
) -> Result<Vec<Vec<Comparison>>> {
    ensure!(runs.len() >= 2, "conformance needs a separate training run");
    ensure!(!kinds.is_empty(), "no measurement kinds to compare");
    ensure!(level > 0.0 && level < 1.0, "invalid level {level}");
    independent(runs.iter().copied())?;
    let mut rows: Vec<_> = folds.clone().map(|_| Vec::with_capacity(kinds.len())).collect();
    let mut grouped: BTreeMap<_, Vec<_>> =
        kinds.keys().map(|kind| (kind, (0..runs.len()).map(|_| Counts::default()).collect())).collect();
    for (i, run) in runs.iter().enumerate() {
        for r in run.readings() {
            let Some(blocks) = grouped.get_mut(&r.kind) else { continue };
            let c = &mut blocks[i];
            match r.value {
                Value::Used(v) => c.used.push(v),
                Value::SetAside(..) => c.aside += 1,
                Value::Unreadable(_) => c.unreadable += 1,
            }
        }
    }
    for ((kind, &(statistic, sampling)), by_run) in kinds.iter().zip(grouped.values()) {
        let pool = Pool::new(by_run, (statistic, sampling) == (Statistic::Mean, SamplingUnit::Reading));
        for (i, rows) in folds.clone().zip(&mut rows) {
            let held = &by_run[i];
            let train_n = pool.used_n - held.used.len();
            let prediction = (train_n != 0).then(|| match statistic {
                Statistic::Range => pool.range_without(i),
                Statistic::Mean => {
                    let m = pool.mean_without(i);
                    Range { min: m, max: m }
                }
            });
            let mut r = row(runs[i], kind, statistic, held, train_n, prediction);
            let numbered = held.used.len() + held.aside;
            let (values, aside) = match sampling {
                SamplingUnit::Run => (pool.run_chance(i, statistic), pool.run_aside(i)),
                SamplingUnit::Reading => (
                    if r.observation.is_none() || prediction.is_none() {
                        None
                    } else {
                        Some(match statistic {
                            Statistic::Range => {
                                (range_chance(train_n, r.n, r.beyond.unwrap_or(0)), range_chance(train_n, r.n, r.n))
                            }
                            Statistic::Mean => pool.reading_mean_chance(i, level, &mut r.resampling_seed),
                        })
                    },
                    (numbered != 0 && train_n + pool.aside_n - held.aside != 0).then(|| {
                        aside_chance(
                            pool.aside_n - held.aside,
                            train_n + pool.aside_n - held.aside,
                            held.aside,
                            numbered,
                        )
                    }),
                ),
            };
            r.sampling = Some(sampling);
            r.chance_floor = values.map(|(_, least)| least);
            r.aside_chance_floor = aside.map(|(_, least)| least);
            r.chance = values.map(|(c, _)| c);
            r.aside_chance = aside.map(|(c, _)| c);
            let rejects = |test: Option<(f64, f64)>| test.is_some_and(|(chance, _)| chance < level);
            r.verdict = if numbered == 0 {
                Verdict::NoObservation
            } else if rejects(values) || rejects(aside) {
                Verdict::Outside
            } else if train_n == 0 {
                Verdict::NoPrediction
            } else if values.is_some_and(|(_, least)| least < level) {
                Verdict::Consistent
            } else {
                Verdict::Undecided
            };
            rows.push(r);
        }
    }
    Ok(rows)
}

#[derive(Clone, Copy)]
struct Fraction {
    // Cross-products of two usize reading counts fit in u128 on supported targets.
    numerator: u128,
    denominator: u128,
}

fn compare_fraction(a: Fraction, b: Fraction) -> std::cmp::Ordering {
    (a.numerator * b.denominator).cmp(&(b.numerator * a.denominator))
}

/// Prefix and suffix totals let each fold exclude its own block without scanning the remaining readings.
fn totals(values: &[f64]) -> Vec<f64> {
    std::iter::once(0.0)
        .chain(values.iter().scan((0.0_f64, 0.0_f64), |(sum, correction), &value| {
            let next = *sum + value;
            *correction += if sum.abs() >= value.abs() { (*sum - next) + value } else { (value - next) + *sum };
            *sum = next;
            Some(next + *correction)
        }))
        .collect()
}

struct Totals {
    before: Vec<f64>,
    after: Vec<f64>,
}

impl Totals {
    fn new(mut values: Vec<f64>) -> Self {
        let before = totals(&values);
        values.reverse();
        Self { before, after: totals(&values) }
    }

    fn without(&self, i: usize) -> f64 {
        self.before[i] + self.after[self.after.len() - i - 2]
    }
}

/// Map the observed range to [0, 1], retaining small differences on a large common offset.
fn unit_range(min: f64, max: f64) -> impl Fn(f64) -> f64 {
    let scale = if (max - min).is_finite() { 1.0 } else { 0.5 };
    let low = min * scale;
    let span = max * scale - low;
    move |x| (x * scale - low) / span
}

struct Pool<'a> {
    blocks: &'a [Counts],
    used_n: usize,
    aside_n: usize,
    means: Vec<Option<f64>>,
    means_sorted: Vec<f64>,
    lows: Vec<(f64, usize)>,
    highs: Vec<(f64, usize)>,
    fractions: Vec<Fraction>,
    scale: f64,
    reading_totals: Totals,
    // Two-valued pools have a hypergeometric mean test, even when their values are huge.
    upper: Option<(Vec<usize>, usize)>,
    normalized: Option<Normalized>,
}

impl<'a> Pool<'a> {
    fn new(blocks: &'a [Counts], reading_mean: bool) -> Self {
        let mut lows = Vec::new();
        let mut highs = Vec::new();
        let mut fractions = Vec::new();
        for (i, b) in blocks.iter().enumerate() {
            if let Some(range) = observe(&b.used, Statistic::Range) {
                lows.push((range.min, i));
                highs.push((range.max, i));
            }
            if let Some(f) = Self::fraction(b) {
                fractions.push(f);
            }
        }
        lows.sort_by(|a, b| a.0.total_cmp(&b.0));
        highs.sort_by(|a, b| b.0.total_cmp(&a.0));
        fractions.sort_by(|a, b| compare_fraction(*a, *b));
        let low = lows.first().map_or(0.0, |x| x.0);
        let high = highs.first().map_or(0.0, |x| x.0);
        // Keep only the exponent so scaling the totals does not introduce a rounded division.
        let magnitude = low.abs().max(high.abs()).max(f64::MIN_POSITIVE);
        let scale = f64::from_bits(magnitude.to_bits() & (0x7ff << 52));
        let means: Vec<_> = blocks.iter().map(|b| (!b.used.is_empty()).then(|| mean(&b.used))).collect();
        let mut means_sorted: Vec<_> = means.iter().copied().flatten().collect();
        means_sorted.sort_by(f64::total_cmp);
        let reading_totals = Totals::new(
            blocks.iter().zip(&means).map(|(b, m)| (m.unwrap_or(0.0) / scale) * b.used.len() as f64).collect(),
        );
        let upper = blocks
            .iter()
            .map(|b| {
                let mut count = 0;
                for &x in &b.used {
                    if x == high && low != high {
                        count += 1;
                    } else if x != low {
                        return None;
                    }
                }
                Some(count)
            })
            .collect::<Option<Vec<_>>>()
            .map(|by_run| {
                let total = by_run.iter().sum();
                (by_run, total)
            });
        let normalized = (reading_mean && upper.is_none()).then(|| Normalized::new(blocks, low, high));
        Self {
            blocks,
            used_n: blocks.iter().map(|b| b.used.len()).sum(),
            aside_n: blocks.iter().map(|b| b.aside).sum(),
            means,
            means_sorted,
            lows,
            highs,
            fractions,
            scale,
            reading_totals,
            upper,
            normalized,
        }
    }

    fn range_without(&self, i: usize) -> Range {
        let first_other = |ranked: &[(f64, usize)]| if ranked[0].1 == i { ranked[1].0 } else { ranked[0].0 };
        Range { min: first_other(&self.lows), max: first_other(&self.highs) }
    }

    fn mean_without(&self, i: usize) -> f64 {
        let n = self.used_n - self.blocks[i].used.len();
        let total = &self.reading_totals;
        let range = self.range_without(i);
        (total.without(i) / n as f64).clamp(range.min / self.scale, range.max / self.scale) * self.scale
    }

    fn run_chance(&self, i: usize, statistic: Statistic) -> Option<(f64, f64)> {
        let center = self.means[i]?;
        let n = self.means_sorted.len();
        if n < 2 {
            return None;
        }
        let (lower, upper) = match statistic {
            Statistic::Mean => (
                self.means_sorted.partition_point(|&m| m <= center),
                n - self.means_sorted.partition_point(|&m| m < center),
            ),
            Statistic::Range => {
                let range = observe(&self.blocks[i].used, Statistic::Range)?;
                (
                    self.lows.partition_point(|&(lo, _)| lo <= range.min),
                    self.highs.partition_point(|&(hi, _)| hi >= range.max),
                )
            }
        };
        // Exchangeability makes the holdout rank uniform in the absence of ties. Count ties in
        // the tail. Bonferroni over the two directions also covers asymmetric populations.
        let least = 2.0 / n as f64;
        Some(((least * lower.min(upper) as f64).min(1.0), least))
    }

    fn fraction(b: &Counts) -> Option<Fraction> {
        let n = b.used.len() + b.aside;
        (n != 0).then_some(Fraction { numerator: b.aside as u128, denominator: n as u128 })
    }

    fn run_aside(&self, i: usize) -> Option<(f64, f64)> {
        let f = Self::fraction(&self.blocks[i])?;
        let n = self.fractions.len();
        let below = self.fractions.partition_point(|&x| compare_fraction(x, f).is_lt());
        (n >= 2).then(|| (((n - below) as f64 / n as f64), 1.0 / n as f64))
    }

    fn reading_mean_chance(&self, i: usize, level: f64, seed: &mut Option<u64>) -> (f64, f64) {
        let held = &self.blocks[i].used;
        let (k, m) = (held.len(), self.used_n - held.len());
        let (drawn, rest) = (m.min(k), m.max(k));
        if let Some((upper, total)) = &self.upper {
            let ones = upper[i];
            let trained = total - ones;
            let (min, max) = (self.lows[0].0, self.highs[0].0);
            // A constant training pool can distinguish a holdout consisting entirely of a
            // different value. Its two-point tail uses the actual sizes of both groups.
            let least = if min == max {
                two_point_mean(m, k, 0, k)
            } else {
                two_point_mean(m, k, trained, 0).min(two_point_mean(m, k, trained, k))
            };
            return (two_point_mean(m, k, trained, ones), least);
        }
        let p = self.normalized.as_ref().expect("continuous reading-mean summaries");
        let target = (p.means[i] - p.total.without(i) / m as f64).abs();
        // Difference of the smaller group's mean from the pooled mean is proportional to the
        // difference between group means. Normalized values lie in [0, 1].
        let observed = target * (rest as f64 / self.used_n as f64);
        let center = p.ranked.before[p.sorted.len()] / self.used_n as f64;
        let low = p.ranked.before[drawn] / drawn as f64;
        let high = p.ranked.after[drawn] / drawn as f64;
        let extreme = (center - low).max(high - center);
        let observed = observed.min(extreme);
        let slack = 32.0 * f64::EPSILON;
        if let Some(count) = resampling::combinations(self.used_n, drawn, WORK / drawn) {
            return exact_mean(&p.sorted, drawn, center, observed - slack, extreme - slack, count);
        }
        if let Some(deals) = resampling::deals(drawn, level) {
            let (value, mut random) = Random::for_design(0x636f_6e66_6f72_6d31, self.used_n, drawn, deals);
            *seed = Some(value);
            let mut pool = p.sorted.clone();
            let (mut far, mut at_extreme) = (0, 0);
            for _ in 0..deals {
                let mut sum = 0.0;
                let mut correction = 0.0;
                for j in 0..drawn {
                    let selected = j + random.index(pool.len() - j);
                    pool.swap(j, selected);
                    let value = pool[j] - correction;
                    let next = sum + value;
                    correction = (next - sum) - value;
                    sum = next;
                }
                let distance = (sum / drawn as f64 - center).abs();
                far += usize::from(distance >= observed - slack);
                at_extreme += usize::from(distance >= extreme - slack);
            }
            let chance = |count| (count + 1) as f64 / (deals + 1) as f64;
            return (chance(far), chance(at_extreme));
        }
        // Hoeffding's convex comparison permits the independent-draw Bernstein bound when
        // sampling without replacement. Both pooled variance and range are fixed under the null.
        let bound = |gap: f64| {
            let d = (gap - slack).max(0.0);
            let variance = p.variance + slack;
            (2.0 * (-0.5 * drawn as f64 * d * d / (variance + d / 3.0)).exp()).min(1.0)
        };
        let mut least = bound(extreme);
        if k == m && p.sorted[drawn - 1] < p.sorted[drawn] {
            // Only the two sorted halves attain maximum separation, so this method
            // can return their exact chance even if the current assignment is not extreme.
            least = 2.0 * (-(1..=drawn).map(|j| ((rest + j) as f64 / j as f64).ln()).sum::<f64>()).exp();
            let train = self.range_without(i);
            let held_range = observe(held, Statistic::Range).expect("holdout has readings");
            if held_range.max < train.min || held_range.min > train.max {
                return (least, least);
            }
        }
        (bound(observed), least)
    }
}

struct Normalized {
    means: Vec<f64>,
    total: Totals,
    sorted: Vec<f64>,
    ranked: Totals,
    variance: f64,
}

impl Normalized {
    fn new(blocks: &[Counts], low: f64, high: f64) -> Self {
        let normalize = unit_range(low, high);
        let mut sorted = Vec::new();
        let means: Vec<_> = blocks
            .iter()
            .map(|b| {
                let start = sorted.len();
                sorted.extend(b.used.iter().copied().map(&normalize));
                if b.used.is_empty() { 0.0 } else { mean(&sorted[start..]) }
            })
            .collect();
        let total = Totals::new(blocks.iter().zip(&means).map(|(b, m)| m * b.used.len() as f64).collect());
        sorted.sort_by(f64::total_cmp);
        // Sum both extremes directly. Subtracting two long prefixes could obscure the
        // largest attainable separation when the draw is small.
        let ranked = Totals::new(sorted.clone());
        let center = ranked.before[sorted.len()] / sorted.len() as f64;
        let squares: Vec<_> = sorted.iter().map(|x| (x - center).powi(2)).collect();
        let variance = mean(&squares);
        Self { means, total, sorted, ranked, variance }
    }
}

// The binary mean difference is proportional to |drawn_ones * n - total_ones * drawn|.
// This also holds for any two distinct reading values, regardless of their scale.
fn two_point_mean(m: usize, k: usize, trained: usize, ones: usize) -> f64 {
    let n = m + k;
    let marked = trained + ones;
    let distance = |count: usize| (count as u128 * n as u128).abs_diff(marked as u128 * k as u128);
    let observed = distance(ones);
    if observed == 0 {
        return 1.0;
    }
    let (least, masses) = hypergeometric(n, marked, k);
    masses.iter().enumerate().filter(|&(i, _)| distance(least + i) >= observed).map(|(_, p)| p).sum::<f64>().min(1.0)
}

fn exact_mean(pool: &[f64], k: usize, center: f64, observed: f64, extreme: f64, count: usize) -> (f64, f64) {
    let n = pool.len();
    let mut chosen: Vec<_> = (0..k).collect();
    let (mut far, mut at_extreme) = (0, 0);
    loop {
        let mut sum = 0.0;
        let mut correction = 0.0;
        for &i in &chosen {
            let value = pool[i] - correction;
            let next = sum + value;
            correction = (next - sum) - value;
            sum = next;
        }
        let distance = (sum / k as f64 - center).abs();
        far += usize::from(distance >= observed);
        at_extreme += usize::from(distance >= extreme);
        let Some(i) = (0..k).rfind(|&i| chosen[i] < n - k + i) else { break };
        let next = chosen[i] + 1;
        for (j, value) in chosen[i..].iter_mut().enumerate() {
            *value = next + j;
        }
    }
    (far as f64 / count as f64, at_extreme as f64 / count as f64)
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

#[cfg(test)]
mod tests {
    use super::{aside_chance, hypergeometric, range_chance, two_point_mean};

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
        // With two ones and two zeroes, two deals out of six keep the groups apart.
        assert!((two_point_mean(2, 2, 0, 2) - 2.0 / 6.0).abs() < 1e-15);
    }
}
