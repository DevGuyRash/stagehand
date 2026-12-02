//! Bounded exact and Monte Carlo inference use a budget measured in sampled values.
pub(crate) const WORK: usize = 1_000_000;

/// How many random deals fit, provided the attainable p-value can reach the decision level.
pub(crate) fn deals(work_per_deal: usize, level: f64) -> Option<usize> {
    let count = (WORK / work_per_deal).min(9_999_usize.max((2.0 / level).ceil() as usize));
    (1.0 / ((count + 1) as f64) < level).then_some(count)
}

/// Count subsets only as far as the caller can afford to enumerate.
pub(crate) fn combinations(n: usize, k: usize, limit: usize) -> Option<usize> {
    let mut count = 1_u128;
    for i in 1..=k.min(n - k) {
        count = count * (n - i + 1) as u128 / i as u128;
        if count > limit as u128 {
            return None;
        }
    }
    Some(count as usize)
}

pub(crate) struct Random(u64);

impl Random {
    /// Seed by test and design sizes only. This keeps the schedule fixed across assignments
    /// and common location shifts. The plus-one tail is a reproducible Monte Carlo approximation,
    /// giving up the exact finite-sample guarantee of fresh random deals under the null.
    pub(crate) fn for_design(domain: u64, population: usize, draw: usize, deals: usize) -> (u64, Self) {
        let seed = [population, draw, deals]
            .into_iter()
            .fold(domain, |seed, size| (seed ^ size as u64).wrapping_mul(0x100_0000_01b3));
        (seed, Self(seed))
    }

    pub(crate) fn index(&mut self, n: usize) -> usize {
        let n = n as u64;
        let reject = n.wrapping_neg() % n;
        loop {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            if z >= reject {
                return (z % n) as usize;
            }
        }
    }
}
