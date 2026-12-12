// SPDX-License-Identifier: Apache-2.0
//! Offline model selection. Adaptive bounds assume an i.i.d. stream of scores
//! in [0,1] per arm. Bootstrap inference uses a separate fixed paired sample.

use crate::{matchmaking_math::cdf, stats_math::normal_critical};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TournamentError {
    InvalidParameter,
    InvalidSample,
    InvalidReference,
    NumericalLimit,
}

impl fmt::Display for TournamentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidParameter => "invalid sample count, probability or tolerance",
            Self::InvalidSample => "invalid observation, arm or model metric",
            Self::InvalidReference => "reference must be weakly worse on every objective",
            Self::NumericalLimit => "statistic exceeds numerical limits",
        })
    }
}

impl std::error::Error for TournamentError {}

fn probability(p: f64) -> bool {
    0.0 < p && p < 1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    Hoeffding,
    EmpiricalBernstein,
}

impl Bound {
    /// Fixed-sample two-sided radius at failure probability alpha. Supply
    /// unbiased sample variance for Bernstein. One observation gives the
    /// trivial unit Bernstein radius. Hoeffding ignores variance.
    pub fn radius(self, n: u32, variance: f64, alpha: f64) -> Result<f64, TournamentError> {
        if n == 0
            || !probability(alpha)
            || (self == Self::EmpiricalBernstein
                && n > 1
                && !(variance >= 0.0 && variance.is_finite()))
        {
            return Err(TournamentError::InvalidParameter);
        }
        Ok(self.radius_log(n, variance, -alpha.ln()))
    }

    fn radius_log(self, n: u32, variance: f64, log_inverse: f64) -> f64 {
        let n = f64::from(n);
        match self {
            Self::Hoeffding => ((std::f64::consts::LN_2 + log_inverse) / (2.0 * n)).sqrt(),
            Self::EmpiricalBernstein if n < 2.0 => 1.0,
            Self::EmpiricalBernstein => {
                // Maurer & Pontil (2009), Thm 4 applied to X and 1-X at alpha/2.
                let log = 4.0_f64.ln() + log_inverse;
                (2.0 * variance * log / n).sqrt() + 7.0 * log / (3.0 * (n - 1.0))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    SuccessiveElimination,
    Lucb,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Sample(Vec<usize>),
    Winner(usize),
}

#[derive(Debug, Default, Clone, Copy)]
struct Arm {
    n: u32,
    mean: f64,
    m2: f64,
}

/// Indices are stable throughout a run. Repeatedly call step and observe
/// one fresh score for each requested index before the next step.
#[derive(Debug)]
pub struct Tournament {
    arms: Vec<Arm>,
    active: Vec<usize>,
    strategy: Strategy,
    bound: Bound,
    epsilon: f64,
    log_budget: f64,
}

impl Tournament {
    pub fn new(
        count: usize,
        strategy: Strategy,
        bound: Bound,
        epsilon: f64,
        delta: f64,
    ) -> Result<Self, TournamentError> {
        if count == 0 || !(0.0..=1.0).contains(&epsilon) || !probability(delta) {
            return Err(TournamentError::InvalidParameter);
        }
        Ok(Self {
            arms: vec![Arm::default(); count],
            active: (0..count).collect(),
            strategy,
            bound,
            epsilon,
            log_budget: (count as f64).ln() - delta.ln(),
        })
    }

    pub fn active(&self) -> &[usize] {
        &self.active
    }

    pub fn observe(&mut self, index: usize, score: f64) -> Result<(), TournamentError> {
        if !(0.0..=1.0).contains(&score) || self.active.binary_search(&index).is_err() {
            return Err(TournamentError::InvalidSample);
        }
        let arm = &mut self.arms[index];
        arm.n = arm
            .n
            .checked_add(1)
            .ok_or(TournamentError::NumericalLimit)?;
        let diff = score - arm.mean;
        arm.mean += diff / f64::from(arm.n);
        arm.m2 += diff * (score - arm.mean);
        Ok(())
    }

    /// Spend delta / (K n(n+1)) on each arm's nth prefix. Summing over
    /// all prefixes telescopes to delta/K regardless of adaptive sampling.
    pub fn interval(&self, index: usize) -> Result<(f64, f64), TournamentError> {
        let arm = self.arms.get(index).ok_or(TournamentError::InvalidSample)?;
        if arm.n == 0 {
            return Ok((0.0, 1.0));
        }
        let n = f64::from(arm.n);
        let variance = arm.m2 / (n - 1.0).max(1.0);
        let radius = self
            .bound
            .radius_log(arm.n, variance, self.log_budget + n.ln() + n.ln_1p());
        Ok(((arm.mean - radius).max(0.0), (arm.mean + radius).min(1.0)))
    }

    /// With probability >= 1-delta all intervals cover simultaneously.
    /// Then no maximizer is eliminated, and at stopping every active rival's mean
    /// is <= the leader's lower bound + epsilon. Exact ties at epsilon=0
    /// can require indefinite sampling.
    pub fn step(&mut self) -> Step {
        if self.active.len() == 1 {
            return Step::Winner(self.active[0]);
        }
        let unseen: Vec<_> = self
            .active
            .iter()
            .copied()
            .filter(|&i| self.arms[i].n == 0)
            .collect();
        if !unseen.is_empty() {
            return Step::Sample(unseen);
        }
        let mut candidates: Vec<_> = self
            .active
            .iter()
            .map(|&i| {
                let (lo, hi) = self.interval(i).expect("active index");
                (i, lo, hi)
            })
            .collect();
        let best_lower = candidates.iter().map(|c| c.1).fold(0.0, f64::max);
        candidates.retain(|c| c.2 >= best_lower);
        self.active = candidates.iter().map(|c| c.0).collect();
        let &(leader, lower, _) = candidates
            .iter()
            .max_by(|a, b| self.arms[a.0].mean.total_cmp(&self.arms[b.0].mean))
            .unwrap();
        let Some(&(rival, _, upper)) = candidates
            .iter()
            .filter(|c| c.0 != leader)
            .max_by(|a, b| a.2.total_cmp(&b.2))
        else {
            return Step::Winner(leader);
        };
        if upper - lower <= self.epsilon {
            Step::Winner(leader)
        } else {
            Step::Sample(match self.strategy {
                Strategy::SuccessiveElimination => self.active.clone(),
                Strategy::Lucb => vec![leader, rival],
            })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Verdict,
    Investigation,
    Decision,
}

#[derive(Debug, Clone, Copy)]
pub struct TaskPair {
    pub category: Category,
    pub a: f64,
    pub b: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bootstrap {
    pub mean_difference: f64,
    pub percentile: (f64, f64),
    pub bca: (f64, f64),
}

// SplitMix64. Reject the incomplete block before reducing modulo n.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    }

    fn index(&mut self, n: usize) -> usize {
        let n = n as u64;
        let threshold = n.wrapping_neg() % n;
        loop {
            let x = self.next();
            if x >= threshold {
                return (x % n) as usize;
            }
        }
    }
}

fn quantile(sorted: &[f64], p: f64) -> f64 {
    let pos = p * (sorted.len() - 1) as f64;
    let a = sorted[pos.floor() as usize];
    let b = sorted[pos.ceil() as usize];
    a + pos.fract() * (b - a)
}

/// Resample A-B within each category at its observed size, weighting each
/// task equally. Sorting before reductions and draws makes results invariant
/// to input order. Singleton strata stay fixed. BCa coverage is approximate:
/// constant samples give point intervals even for nonconstant populations.
pub fn stratified_paired_bootstrap(
    tasks: &[TaskPair],
    draws: u32,
    confidence: f64,
    seed: u64,
) -> Result<Bootstrap, TournamentError> {
    if tasks.is_empty() || draws < 2 || !probability(confidence) {
        return Err(TournamentError::InvalidParameter);
    }
    let mut groups: [Vec<f64>; 3] = Default::default();
    for task in tasks {
        let d = task.a - task.b;
        if !d.is_finite() {
            return Err(TournamentError::InvalidSample);
        }
        groups[task.category as usize].push(d);
    }
    for g in &mut groups {
        g.sort_unstable_by(f64::total_cmp);
    }
    let n = tasks.len() as f64;
    let estimate = groups.iter().flatten().sum::<f64>() / n;
    if !estimate.is_finite() {
        return Err(TournamentError::NumericalLimit);
    }

    // For fixed stratum weights n_h/N the jackknife influence divided by
    // n_h is (d_hi - mean_h)/N. The common 1/N cancels in acceleration.
    let mut second = 0.0;
    let mut third = 0.0;
    for g in groups.iter().filter(|g| g.len() > 1) {
        let mean = g.iter().sum::<f64>() / g.len() as f64;
        for d in g {
            let x = d - mean;
            second += x * x;
            third += x * x * x;
        }
    }
    let acceleration = if second == 0.0 {
        0.0
    } else {
        third / (6.0 * second * second.sqrt())
    };
    if !acceleration.is_finite() || !second.is_finite() {
        return Err(TournamentError::NumericalLimit);
    }
    let mut rng = Rng(seed);
    let mut samples = Vec::with_capacity(draws as usize);
    let mut rank = 0.0_f64;
    for _ in 0..draws {
        let mut sum = 0.0;
        for g in &groups {
            for _ in 0..g.len() {
                sum += g[rng.index(g.len())];
            }
        }
        let value = sum / n;
        if !value.is_finite() {
            return Err(TournamentError::NumericalLimit);
        }
        if value < estimate {
            rank += 1.0;
        } else if value == estimate {
            rank += 0.5;
        }
        samples.push(value);
    }
    samples.sort_unstable_by(f64::total_cmp);
    // Midrank ties for discrete outcomes, half a draw at either extreme.
    let count = f64::from(draws);
    let p = rank.clamp(0.5, count - 0.5) / count;
    let bias = normal_critical((2.0 * p - 1.0).abs()).copysign(p - 0.5);
    let adjusted = |z: f64| {
        let t = bias + z;
        let denominator = 1.0 - acceleration * t;
        if denominator <= 0.0 {
            return Err(TournamentError::NumericalLimit);
        }
        Ok(quantile(&samples, cdf(bias + t / denominator)))
    };
    let tail = (1.0 - confidence) / 2.0;
    let z = normal_critical(confidence);
    Ok(Bootstrap {
        mean_difference: estimate,
        percentile: (quantile(&samples, tail), quantile(&samples, 1.0 - tail)),
        bca: (adjusted(-z)?, adjusted(z)?),
    })
}

/// Maximize pass rate and minimize both costs.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Metrics {
    pub pass_rate: f64,
    pub p95_latency_ms: f64,
    pub tokens_per_pass: f64,
}

impl Metrics {
    fn valid(self) -> bool {
        (0.0..=1.0).contains(&self.pass_rate)
            && [self.p95_latency_ms, self.tokens_per_pass]
                .iter()
                .all(|&x| x.is_finite() && x >= 0.0)
    }
    fn covers(self, other: Self) -> bool {
        self.pass_rate >= other.pass_rate
            && self.p95_latency_ms <= other.p95_latency_ms
            && self.tokens_per_pass <= other.tokens_per_pass
    }
}

/// Non-dominated original indices, retaining equally performing arms.
pub fn pareto_frontier(points: &[Metrics]) -> Result<Vec<usize>, TournamentError> {
    if !points.iter().all(|p| p.valid()) {
        return Err(TournamentError::InvalidSample);
    }
    Ok(points
        .iter()
        .enumerate()
        .filter_map(|(i, &point)| {
            (!points.iter().any(|&p| p != point && p.covers(point))).then_some(i)
        })
        .collect())
}

/// Union volume of boxes between the models and a common worse reference.
/// Sweep quality slabs and integrate the latency/token staircase in each.
/// O(n²) time and O(n) space, with no discretization or sampling.
pub fn hypervolume(points: &[Metrics], reference: Metrics) -> Result<f64, TournamentError> {
    let mut front = pareto_frontier(points)?;
    if !reference.valid() || points.iter().any(|p| !p.covers(reference)) {
        return Err(TournamentError::InvalidReference);
    }
    front.sort_by(|&i, &j| {
        points[i]
            .p95_latency_ms
            .total_cmp(&points[j].p95_latency_ms)
    });
    let mut levels: Vec<_> = front.iter().map(|&i| points[i].pass_rate).collect();
    levels.sort_unstable_by(f64::total_cmp);
    levels.dedup();
    let mut bottom = reference.pass_rate;
    let mut volume = 0.0;
    for top in levels {
        let mut tokens = reference.tokens_per_pass;
        for &i in &front {
            let p = points[i];
            if p.pass_rate >= top && p.tokens_per_pass < tokens {
                volume += (top - bottom)
                    * (reference.p95_latency_ms - p.p95_latency_ms)
                    * (tokens - p.tokens_per_pass);
                tokens = p.tokens_per_pass;
            }
        }
        bottom = top;
    }
    if volume.is_finite() {
        Ok(volume)
    } else {
        Err(TournamentError::NumericalLimit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Category::*;

    #[test]
    fn fixed_and_anytime_bounds() {
        let h = Bound::Hoeffding;
        let b = Bound::EmpiricalBernstein;
        assert!((h.radius(100, 0.0, 0.05).unwrap() - (40_f64.ln() / 200.0).sqrt()).abs() < 1e-14);
        let expected = (0.4 * 80_f64.ln() / 100.0).sqrt() + 7.0 * 80_f64.ln() / 297.0;
        assert!((b.radius(100, 0.2, 0.05).unwrap() - expected).abs() < 1e-14);
        assert_eq!(b.radius(1, 0.0, 0.05), Ok(1.0));
        let mut t = Tournament::new(2, Strategy::Lucb, b, 0.0, 0.05).unwrap();
        for i in 0..1000 {
            t.observe(0, f64::from(i % 2)).unwrap();
        }
        let r = b
            .radius(1000, 250.0 / 999.0, 0.05 / (2.0 * 1000.0 * 1001.0))
            .unwrap();
        let (lo, hi) = t.interval(0).unwrap();
        assert!((lo - 0.5 + r).abs() < 1e-14 && (hi - 0.5 - r).abs() < 1e-14);
        assert_eq!(t.interval(1), Ok((0.0, 1.0)));
    }

    #[test]
    fn adaptive_schedules_eliminate_and_identify() {
        for strategy in [Strategy::SuccessiveElimination, Strategy::Lucb] {
            for bound in [Bound::Hoeffding, Bound::EmpiricalBernstein] {
                let mut t = Tournament::new(4, strategy, bound, 0.01, 0.05).unwrap();
                assert_eq!(t.step(), Step::Sample(vec![0, 1, 2, 3]));
                for i in 0..4 {
                    t.observe(i, [0.0, 0.4, 1.0, 0.5][i]).unwrap();
                }
                let mut reduced = false;
                for round in 1..=2000 {
                    match t.step() {
                        Step::Winner(i) => {
                            assert_eq!(i, 2);
                            assert!(!t.active().contains(&0));
                            assert!(t.observe(0, 0.0).is_err());
                            reduced = true;
                            break;
                        }
                        Step::Sample(ids) => {
                            if strategy == Strategy::Lucb {
                                assert_eq!(ids.len(), 2);
                                assert_eq!(ids[0], 2);
                                assert_ne!(ids[1], 2);
                            } else {
                                assert_eq!(ids, t.active());
                            }
                            for i in ids {
                                t.observe(i, [0.0, 0.4, 1.0, 0.5][i]).unwrap();
                            }
                            assert!(round < 2000);
                        }
                    }
                }
                assert!(reduced);
            }
        }
    }

    #[test]
    fn epsilon_stops_without_eliminating_ties() {
        let mut t = Tournament::new(2, Strategy::Lucb, Bound::Hoeffding, 0.2, 0.05).unwrap();
        for _ in 0..1000 {
            t.observe(0, 0.5).unwrap();
            t.observe(1, 0.5).unwrap();
        }
        assert!(matches!(t.step(), Step::Winner(_)));
        assert_eq!(t.active(), &[0, 1]);
    }

    fn pair(category: Category, a: f64, b: f64) -> TaskPair {
        TaskPair { category, a, b }
    }

    #[test]
    fn fixed_strata_and_pairs_have_point_intervals() {
        let tasks = [
            pair(Verdict, 1.0, 0.0),
            pair(Decision, 0.0, 1.0),
            pair(Investigation, 3.0, 1.0),
            pair(Investigation, 9.0, 7.0),
        ];
        let r = stratified_paired_bootstrap(&tasks, 500, 0.95, 9).unwrap();
        assert_eq!(r.mean_difference, 1.0);
        assert_eq!(r.percentile, (1.0, 1.0));
        assert_eq!(r.bca, r.percentile);
    }

    #[test]
    fn skew_correction_and_permutation_invariance() {
        let mut tasks = [pair(Verdict, 0.0, 0.0); 10];
        tasks[0].a = 10.0;
        tasks[1].category = Decision;
        tasks[2].category = Investigation;
        let run = |tasks: &[TaskPair]| stratified_paired_bootstrap(tasks, 10000, 0.95, 42).unwrap();
        let r = run(&tasks);
        assert_eq!(r.percentile, (0.0, 3.0));
        assert!(r.bca.1 > r.percentile.1);
        tasks.reverse();
        assert_eq!(run(&tasks), r);
    }

    #[test]
    fn seeded_gaussian_and_bernoulli_coverage() {
        let mut rng = Rng(81);
        let mut uniform = || ((rng.next() >> 12) as f64 + 0.5) / (1_u64 << 52) as f64;
        for gaussian in [true, false] {
            let mut covered = 0;
            for seed in 0..200 {
                let tasks: Vec<_> = (0..72)
                    .map(|i| {
                        let category = [Verdict, Decision, Investigation][i % 3];
                        if gaussian {
                            let z = (-2.0 * uniform().ln()).sqrt()
                                * (std::f64::consts::TAU * uniform()).cos();
                            pair(category, 1.25 + z, 1.0)
                        } else {
                            pair(
                                category,
                                f64::from(uniform() < 0.625),
                                f64::from(uniform() < 0.375),
                            )
                        }
                    })
                    .collect();
                let (lo, hi) = stratified_paired_bootstrap(&tasks, 499, 0.95, seed)
                    .unwrap()
                    .bca;
                covered += i32::from((lo..=hi).contains(&0.25));
            }
            eprintln!("Gaussian={gaussian}, BCa coverage {covered}/200");
            assert!((178..=199).contains(&covered));
        }
    }

    fn metrics(pass_rate: f64, p95_latency_ms: f64, tokens_per_pass: f64) -> Metrics {
        Metrics {
            pass_rate,
            p95_latency_ms,
            tokens_per_pass,
        }
    }

    #[test]
    fn staircase_union_counts_overlap_once() {
        let a = metrics(1.0, 3.0, 1.0);
        let b = metrics(0.5, 1.0, 2.0);
        let points = [a, b, a, metrics(0.5, 3.0, 2.0)];
        let reference = metrics(0.0, 4.0, 4.0);
        assert_eq!(pareto_frontier(&points).unwrap(), vec![0, 1, 2]);
        // Volumes 3 and 3 intersect in 0.5 * 1 * 2.
        assert_eq!(hypervolume(&points, reference), Ok(5.0));
        assert_eq!(hypervolume(&[b, a], reference), Ok(5.0));
        assert_eq!(hypervolume(&[], reference), Ok(0.0));
        assert!(hypervolume(&points, a).is_err());
    }

    #[test]
    fn reject_invalid_inputs() {
        assert!(Tournament::new(0, Strategy::Lucb, Bound::Hoeffding, 0.1, 0.05).is_err());
        assert!(Bound::Hoeffding.radius(0, 0.0, 0.1).is_err());
        assert!(Bound::EmpiricalBernstein.radius(3, -1.0, 0.1).is_err());
        assert!(stratified_paired_bootstrap(&[], 500, 0.95, 0).is_err());
        assert!(
            stratified_paired_bootstrap(&[pair(Verdict, f64::NAN, 0.0)], 500, 0.95, 0).is_err()
        );
        assert!(pareto_frontier(&[metrics(0.5, -1.0, 0.0)]).is_err());
    }
}
