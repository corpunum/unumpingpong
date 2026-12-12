// SPDX-License-Identifier: Apache-2.0
//! Offline Pareto identification for bounded rewards, all maximized. Convert
//! latency and cost to speed and efficiency scores before recording a pull.
//! Assume each arm supplies an i.i.d. stream of vectors. Coordinates within
//! a vector need not be independent. Exact ties at a decision boundary can
//! require infinitely many samples, so callers should impose a pull budget.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Empty,
    Dimension,
    InvalidReward,
    InvalidDelta,
    InvalidEpsilon,
    UnknownArm,
    InconsistentBounds,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "expected at least one arm or point",
            Self::Dimension => "invalid objective count",
            Self::InvalidReward => "expected finite scores in [0, 1]",
            Self::InvalidDelta => "expected delta in (0, 1)",
            Self::InvalidEpsilon => "expected epsilon in [0, 1]",
            Self::UnknownArm => "unknown arm index",
            Self::InconsistentBounds => "confidence intervals have empty intersection",
        })
    }
}
impl std::error::Error for Error {}

fn validate(row: &[f64], dimensions: usize) -> Result<(), Error> {
    if dimensions == 0 || row.len() != dimensions {
        return Err(Error::Dimension);
    }
    if !row.iter().all(|x| (0.0..=1.0).contains(x)) {
        return Err(Error::InvalidReward);
    }
    Ok(())
}

fn check_epsilon(eps: f64) -> Result<(), Error> {
    if !(0.0..=1.0).contains(&eps) {
        return Err(Error::InvalidEpsilon);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default)]
struct Moments {
    mean: f64,
    m2: f64,
}

impl Moments {
    fn update(&mut self, x: f64, n: f64) {
        let diff = x - self.mean;
        self.mean += diff / n;
        self.m2 += diff * (x - self.mean);
    }

    fn variance(self, n: f64) -> f64 {
        self.m2 / (n - 1.0)
    }
}

#[derive(Debug, Clone)]
pub struct Arm {
    pulls: u64,
    moments: Vec<Moments>,
    lower: Vec<f64>,
    upper: Vec<f64>,
}

impl Arm {
    pub fn pulls(&self) -> u64 {
        self.pulls
    }

    pub fn mean(&self, d: usize) -> Option<f64> {
        self.moments
            .get(d)
            .filter(|_| self.pulls > 0)
            .map(|s| s.mean)
    }

    pub fn sample_variance(&self, d: usize) -> Option<f64> {
        self.moments
            .get(d)
            .filter(|_| self.pulls >= 2)
            .map(|s| s.variance(self.pulls as f64))
    }

    /// Running intersection of all confidence rectangles for this arm.
    pub fn bounds(&self) -> (&[f64], &[f64]) {
        (&self.lower, &self.upper)
    }

    fn width(&self) -> f64 {
        self.upper
            .iter()
            .zip(&self.lower)
            .map(|(u, l)| u - l)
            .fold(0.0, f64::max)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    CertifiedPareto,
    CertifiedDominated,
    Uncertain,
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub status: Vec<Status>,
    /// None when every arm is classified.
    pub next_arm: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Bandit {
    arms: Vec<Arm>,
    epsilon: f64,
    log_factor: f64,
}

impl Bandit {
    pub fn new(arms: usize, dimensions: usize, delta: f64, epsilon: f64) -> Result<Self, Error> {
        if arms == 0 {
            return Err(Error::Empty);
        }
        if dimensions == 0 {
            return Err(Error::Dimension);
        }
        if !(delta > 0.0 && delta < 1.0) {
            return Err(Error::InvalidDelta);
        }
        check_epsilon(epsilon)?;
        let arm = Arm {
            pulls: 0,
            moments: vec![Moments::default(); dimensions],
            lower: vec![0.0; dimensions],
            upper: vec![1.0; dimensions],
        };
        Ok(Self {
            arms: vec![arm; arms],
            epsilon,
            log_factor: (4.0 * arms as f64 * dimensions as f64).ln() - delta.ln(),
        })
    }

    pub fn arms(&self) -> &[Arm] {
        &self.arms
    }

    /// Two-sided Maurer-Pontil empirical Bernstein bound. Allocate
    /// delta/(2 K D n(n-1)) per tail for n >= 2. Since sum 1/(n(n-1)) = 1,
    /// the union bound covers every adaptive stopping time with probability
    /// at least 1-delta. The first observation leaves the full unit interval.
    /// O(D) work per pull, independent of history. Errors leave the arm intact.
    pub fn observe(&mut self, index: usize, scores: &[f64]) -> Result<(), Error> {
        let arm = self.arms.get_mut(index).ok_or(Error::UnknownArm)?;
        validate(scores, arm.moments.len())?;
        let mut updated = arm.clone();
        updated.pulls += 1;
        let n = updated.pulls as f64;
        let log = self.log_factor + (n * (n - 1.0)).max(1.0).ln();
        for (d, &x) in scores.iter().enumerate() {
            let s = &mut updated.moments[d];
            s.update(x, n);
            if n >= 2.0 {
                let radius = (2.0 * s.variance(n) * log / n).sqrt() + 7.0 * log / (3.0 * (n - 1.0));
                updated.lower[d] = arm.lower[d].max(s.mean - radius);
                updated.upper[d] = arm.upper[d].min(s.mean + radius);
                if updated.lower[d] > updated.upper[d] {
                    return Err(Error::InconsistentBounds);
                }
            }
        }
        *arm = updated;
        Ok(())
    }

    /// Retire dominated arms immediately. A survivor is retired as Pareto
    /// once no unresolved comparison touches it in either direction. Even
    /// an unbeaten arm may still need tighter bounds to eliminate a rival.
    /// Rank both endpoints by max interval width times (1 + largest
    /// possible dominance margin). Break ties by fewer pulls then index.
    pub fn decide(&self) -> Decision {
        use Status::*;
        let mut status = vec![CertifiedPareto; self.arms.len()];
        for (i, a) in self.arms.iter().enumerate() {
            if self
                .arms
                .iter()
                .enumerate()
                .any(|(j, b)| i != j && margin(&a.upper, &b.lower, self.epsilon).is_some())
            {
                status[i] = CertifiedDominated;
            }
        }
        let mut best = None;
        let mut best_score = 0.0;
        for (i, a) in self.arms.iter().enumerate() {
            if status[i] == CertifiedDominated {
                continue;
            }
            let mut gap: Option<f64> = None;
            for (j, b) in self.arms.iter().enumerate() {
                if i == j || status[j] == CertifiedDominated {
                    continue;
                }
                for g in [
                    margin(&a.lower, &b.upper, self.epsilon),
                    margin(&b.lower, &a.upper, self.epsilon),
                ]
                .into_iter()
                .flatten()
                {
                    gap = Some(gap.unwrap_or_default().max(g));
                }
            }
            if let Some(g) = gap {
                status[i] = Uncertain;
                let score = a.width() * (1.0 + g);
                if best.is_none_or(|j: usize| {
                    score > best_score || (score == best_score && a.pulls < self.arms[j].pulls)
                }) {
                    best = Some(i);
                    best_score = score;
                }
            }
        }
        Decision {
            status,
            next_arm: best,
        }
    }
}

// Some iff b dominates a. Compare the shifted endpoints directly so that
// exact equality in one coordinate is allowed, but equality in all is not.
fn margin(a: &[f64], b: &[f64], eps: f64) -> Option<f64> {
    let mut gap = f64::INFINITY;
    let mut strict = false;
    for (&x, &y) in a.iter().zip(b) {
        let shifted = x + eps;
        if shifted > y {
            return None;
        }
        strict |= shifted < y;
        gap = gap.min(y - shifted);
    }
    strict.then_some(gap)
}

fn dimensions(points: &[Vec<f64>]) -> Result<usize, Error> {
    let d = points.first().ok_or(Error::Empty)?.len();
    for row in points {
        validate(row, d)?;
    }
    Ok(d)
}

/// Indices in input order. Use zero epsilon for the ordinary Pareto front.
/// Duplicate non-dominated arms retain their separate identities.
pub fn pareto_front(points: &[Vec<f64>], epsilon: f64) -> Result<Vec<usize>, Error> {
    dimensions(points)?;
    check_epsilon(epsilon)?;
    Ok(points
        .iter()
        .enumerate()
        .filter_map(|(i, a)| (!points.iter().any(|b| margin(a, b, epsilon).is_some())).then_some(i))
        .collect())
}

/// Arithmetic mean of Euclidean nearest-neighbor distances.
pub fn gd(estimate: &[Vec<f64>], truth: &[Vec<f64>]) -> Result<f64, Error> {
    if dimensions(estimate)? != dimensions(truth)? {
        return Err(Error::Dimension);
    }
    let mut total = 0.0;
    for x in estimate {
        total += truth
            .iter()
            .map(|y| x.iter().zip(y).map(|(a, b)| (a - b).powi(2)).sum::<f64>())
            .fold(f64::INFINITY, f64::min)
            .sqrt();
    }
    Ok(total / estimate.len() as f64)
}

pub fn igd(estimate: &[Vec<f64>], truth: &[Vec<f64>]) -> Result<f64, Error> {
    gd(truth, estimate)
}

// Descending x sweep. At every slab the active boxes share the origin.
fn area(points: &[Vec<f64>], min_z: Option<f64>) -> f64 {
    let mut height: f64 = 0.0;
    let mut area = 0.0;
    for p in points {
        if min_z.is_none_or(|z| p[2] >= z) && p[1] > height {
            area += p[0] * (p[1] - height);
            height = p[1];
        }
    }
    area
}

/// Exact union of origin-anchored boxes in two or three dimensions.
pub fn hypervolume(points: &[Vec<f64>]) -> Result<f64, Error> {
    let d = dimensions(points)?;
    if !matches!(d, 2 | 3) {
        return Err(Error::Dimension);
    }
    let mut sorted = points.to_vec();
    sorted.sort_unstable_by(|a, b| b[0].total_cmp(&a[0]));
    if d == 2 {
        return Ok(area(&sorted, None));
    }
    let mut levels: Vec<_> = points.iter().map(|p| p[2]).collect();
    levels.sort_unstable_by(f64::total_cmp);
    levels.dedup();
    let mut volume = 0.0;
    let mut previous = 0.0;
    for z in levels {
        volume += (z - previous) * area(&sorted, Some(z));
        previous = z;
    }
    Ok(volume)
}

/// Absolute error in dominated hypervolume relative to the reference front.
pub fn hypervolume_difference(estimate: &[Vec<f64>], truth: &[Vec<f64>]) -> Result<f64, Error> {
    if dimensions(estimate)? != dimensions(truth)? {
        return Err(Error::Dimension);
    }
    Ok((hypervolume(truth)? - hypervolume(estimate)?).abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Status::*;

    // SplitMix64. Separate streams per arm keep draws paired across policies.
    #[derive(Clone)]
    struct Rng(u64);
    impl Rng {
        fn draw(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn run(means: &[Vec<f64>], seed: u64, adaptive: bool) -> (Vec<usize>, usize) {
        let k = means.len();
        let d = means[0].len();
        let mut rng: Vec<_> = (0..k).map(|i| Rng(seed * 100 + i as u64)).collect();
        let mut bandit = Bandit::new(k, d, 0.05, 0.02).unwrap();
        let mut sample = vec![0.0; d];
        for pulls in 0..100_000 {
            let decision = bandit.decide();
            let Some(next) = decision.next_arm else {
                let front = (0..k)
                    .filter(|&i| decision.status[i] == CertifiedPareto)
                    .collect();
                return (front, pulls);
            };
            assert_eq!(decision.status[next], Uncertain);
            let i = if adaptive { next } else { pulls % k };
            for (x, m) in sample.iter_mut().zip(&means[i]) {
                *x = m + 0.12 * (rng[i].draw() - 0.5);
            }
            bandit.observe(i, &sample).unwrap();
        }
        panic!("budget exhausted for seed {seed}, adaptive={adaptive}")
    }

    #[test]
    fn seeded_recovery_and_savings() {
        let (mut correct, mut adaptive, mut uniform) = (0, 0, 0);
        for seed in 1..=100 {
            let mut rng = Rng(seed);
            let k = 6 + seed as usize % 7;
            let d = 2 + seed as usize % 2;
            // A close pair of contenders and a heterogeneous lower tier.
            // Alternate trade-offs and dominance, randomizing the arm order.
            let mut means: Vec<Vec<_>> = (0..k)
                .map(|_| (0..d).map(|_| 0.08 + 0.29 * rng.draw()).collect())
                .collect();
            for j in 0..d {
                means[0][j] = 0.74 + 0.05 * rng.draw();
                means[1][j] = means[0][j]
                    + if j == 0 && seed % 4 < 2 {
                        0.13
                    } else {
                        -0.12 - 0.06 * rng.draw()
                    };
            }
            for i in (1..k).rev() {
                means.swap(i, (rng.draw() * (i + 1) as f64) as usize);
            }
            let truth = pareto_front(&means, 0.02).unwrap();
            let (a, na) = run(&means, seed, true);
            let (u, nu) = run(&means, seed, false);
            assert_eq!(u, truth, "uniform seed {seed}");
            correct += usize::from(a == truth);
            adaptive += na;
            uniform += nu;
        }
        eprintln!("{correct}/100 exact, adaptive {adaptive}, uniform {uniform}");
        assert!(correct >= 95);
        assert!(10 * adaptive <= 7 * uniform);
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-12, "{a} vs {b}");
    }

    #[test]
    fn welford_matches_two_pass() {
        let mut b = Bandit::new(1, 2, 0.05, 0.0).unwrap();
        let mut rng = Rng(123);
        let rows: Vec<_> = (0..4096)
            .map(|_| [rng.draw(), 0.9 + rng.draw() * 1e-6])
            .collect();
        for row in &rows {
            b.observe(0, row).unwrap();
        }
        let arm = &b.arms()[0];
        for d in 0..2 {
            let mean = rows.iter().map(|r| r[d]).sum::<f64>() / rows.len() as f64;
            let variance =
                rows.iter().map(|r| (r[d] - mean).powi(2)).sum::<f64>() / (rows.len() - 1) as f64;
            close(arm.mean(d).unwrap(), mean);
            close(arm.sample_variance(d).unwrap(), variance);
        }
    }

    #[test]
    fn cold_start() {
        let mut b = Bandit::new(2, 2, 0.05, 0.0).unwrap();
        assert_eq!(b.arms()[0].mean(0), None);
        b.observe(0, &[0.0, 1.0]).unwrap();
        assert_eq!(b.arms()[0].sample_variance(0), None);
        assert_eq!(b.arms()[0].bounds(), (&[0.0, 0.0][..], &[1.0, 1.0][..]));
        assert_eq!(b.decide().next_arm, Some(1));
    }

    #[test]
    fn anytime_union_correction() {
        let mut b = Bandit::new(3, 2, 0.05, 0.0).unwrap();
        for _ in 0..500 {
            b.observe(0, &[0.5; 2]).unwrap();
        }
        let r = 7.0 * (4.0_f64 * 3.0 * 2.0 * 500.0 * 499.0 / 0.05).ln() / (3.0 * 499.0);
        let (l, u) = b.arms()[0].bounds();
        close(l[0], 0.5 - r);
        close(u[1], 0.5 + r);
    }

    #[test]
    fn variance_widens_bounds() {
        let mut b = Bandit::new(2, 2, 0.05, 0.0).unwrap();
        for i in 0..1000 {
            b.observe(0, &[0.5, (i % 2) as f64]).unwrap();
        }
        let (l, u) = b.arms()[0].bounds();
        assert!(u[1] - l[1] > u[0] - l[0]);
    }

    #[test]
    fn single_arm_needs_no_pulls() {
        let result = Bandit::new(1, 3, 0.05, 0.0).unwrap().decide();
        assert_eq!(result.status, [CertifiedPareto]);
        assert_eq!(result.next_arm, None);
    }

    #[test]
    fn strict_shifted_boundary() {
        assert_eq!(margin(&[0.25, 0.5], &[0.5, 0.75], 0.25), None);
        assert_eq!(margin(&[0.25, 0.5], &[0.5, 1.0], 0.25), Some(0.0));
        assert_eq!(margin(&[0.25, 0.5], &[0.49, 1.0], 0.25), None);
    }

    #[test]
    fn only_uncertain_arms_selected() {
        let mut b = Bandit::new(4, 2, 0.05, 0.0).unwrap();
        for _ in 0..600 {
            for (i, p) in [[0.95, 0.1], [0.35, 0.8], [0.37, 0.78], [0.0, 0.0]]
                .iter()
                .enumerate()
            {
                b.observe(i, p).unwrap();
            }
        }
        let result = b.decide();
        assert_eq!(
            result.status,
            [CertifiedPareto, Uncertain, Uncertain, CertifiedDominated]
        );
        assert!(matches!(result.next_arm, Some(1 | 2)));
    }

    #[test]
    fn maximum_weighted_gap() {
        let mut b = Bandit::new(3, 2, 0.05, 0.0).unwrap();
        for (arm, (l, u)) in b.arms.iter_mut().zip([(0.1, 0.5), (0.2, 0.6), (0.4, 0.8)]) {
            arm.lower.fill(l);
            arm.upper.fill(u);
        }
        assert_eq!(b.decide().next_arm, Some(0));
        b.arms[0].upper.fill(0.48);
        assert_eq!(b.decide().next_arm, Some(2));
    }

    #[test]
    fn single_dominant_box() {
        for d in [2, 3] {
            let p = vec![vec![0.4; d], vec![0.8; d], vec![0.2; d]];
            assert_eq!(pareto_front(&p, 0.0).unwrap(), [1]);
            close(hypervolume(&p).unwrap(), 0.8_f64.powi(d as i32));
        }
    }

    #[test]
    fn staircase_and_duplicate_ties() {
        let p = [
            vec![0.5, 1.0],
            vec![1.0, 0.5],
            vec![0.5, 1.0],
            vec![0.5, 0.5],
        ];
        assert_eq!(pareto_front(&p, 0.0).unwrap(), [0, 1, 2]);
        close(hypervolume(&p).unwrap(), 0.75);
        close(hypervolume_difference(&p[..1], &p).unwrap(), 0.25);
    }

    #[test]
    fn three_way_tradeoff() {
        let mut p = vec![
            vec![1.0, 0.5, 0.5],
            vec![0.5, 1.0, 0.5],
            vec![0.5, 0.5, 1.0],
        ];
        assert_eq!(pareto_front(&p, 0.0).unwrap(), [0, 1, 2]);
        close(hypervolume(&p).unwrap(), 0.5);
        p.push(p[0].clone());
        assert_eq!(pareto_front(&p, 0.0).unwrap(), [0, 1, 2, 3]);
        close(hypervolume_difference(&p[..1], &p).unwrap(), 0.25);
    }

    #[test]
    fn epsilon_changes_front() {
        let p = [vec![0.5; 2], vec![0.625; 2]];
        assert_eq!(pareto_front(&p, 0.0).unwrap(), [1]);
        assert_eq!(pareto_front(&p, 0.125).unwrap(), [0, 1]);
    }

    #[test]
    fn epsilon_can_preserve_a_weaker_arm() {
        let mut exact = Bandit::new(2, 2, 0.05, 0.0).unwrap();
        let mut tolerant = Bandit::new(2, 2, 0.05, 0.25).unwrap();
        for b in [&mut exact, &mut tolerant] {
            for _ in 0..1500 {
                b.observe(0, &[0.4, 0.2]).unwrap();
                b.observe(1, &[0.525, 0.8]).unwrap();
            }
        }
        assert_eq!(exact.decide().status, [CertifiedDominated, CertifiedPareto]);
        assert_eq!(tolerant.decide().status, [CertifiedPareto; 2]);
    }

    #[test]
    fn disjoint_intervals_fail_without_partial_update() {
        let mut b = Bandit::new(1, 2, 0.05, 0.0).unwrap();
        for _ in 0..1000 {
            b.observe(0, &[0.0, 0.0]).unwrap();
        }
        // A change in the second coordinate violates the stationary model.
        for _ in 0..1000 {
            let before = b.arms()[0].clone();
            if let Err(error) = b.observe(0, &[0.01, 1.0]) {
                assert_eq!(error, Error::InconsistentBounds);
                let after = &b.arms()[0];
                assert_eq!(after.pulls(), before.pulls());
                assert_eq!(after.mean(0), before.mean(0));
                assert_eq!(after.bounds(), before.bounds());
                return;
            }
        }
        panic!("expected disjoint intervals");
    }

    #[test]
    fn directed_distances() {
        let p = [vec![0.0, 0.4], vec![0.3, 0.0]];
        close(gd(&p[..1], &p).unwrap(), 0.0);
        close(igd(&p[..1], &p).unwrap(), 0.25);
    }

    #[test]
    fn invalid_config() {
        for delta in [0.0, -0.1, 1.0, 1.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                Bandit::new(1, 2, delta, 0.0).unwrap_err(),
                Error::InvalidDelta
            );
        }
        for eps in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                Bandit::new(1, 2, 0.1, eps).unwrap_err(),
                Error::InvalidEpsilon
            );
            assert_eq!(pareto_front(&[vec![0.5]], eps), Err(Error::InvalidEpsilon));
        }
    }

    #[test]
    fn invalid_observations_atomic() {
        let mut b = Bandit::new(1, 2, 0.05, 0.0).unwrap();
        for x in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
            assert_eq!(b.observe(0, &[0.3, x]), Err(Error::InvalidReward));
        }
        assert_eq!(b.observe(0, &[0.1]), Err(Error::Dimension));
        assert_eq!(b.observe(1, &[0.1; 2]), Err(Error::UnknownArm));
        assert_eq!(b.arms()[0].pulls(), 0);
    }

    #[test]
    fn empty_or_malformed_inputs() {
        assert_eq!(Bandit::new(0, 2, 0.05, 0.0).unwrap_err(), Error::Empty);
        assert_eq!(Bandit::new(2, 0, 0.05, 0.0).unwrap_err(), Error::Dimension);
        assert_eq!(pareto_front(&[], 0.0), Err(Error::Empty));
        assert_eq!(gd(&[], &[]), Err(Error::Empty));
        assert_eq!(igd(&[vec![0.0]], &[vec![0.0; 2]]), Err(Error::Dimension));
        assert_eq!(hypervolume(&[vec![0.0; 4]]), Err(Error::Dimension));
        assert_eq!(
            hypervolume(&[vec![0.0; 2], vec![0.0; 3]]),
            Err(Error::Dimension)
        );
        assert_eq!(hypervolume(&[vec![f64::NAN; 2]]), Err(Error::InvalidReward));
    }
}
