// SPDX-License-Identifier: Apache-2.0
//! Statistical inference for independent Bernoulli rallies and paired model comparisons.
//! Interval functions take a two-sided confidence level (e.g. 0.95). Counts use
//! the same width as the golden-run report, except for aggregated tournament and pass@k data.

use std::fmt;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum StatsError {
    InvalidCounts,
    InvalidProbability,
    InvalidTournament,
    /// The numerical work limit was reached or the result exceeds floating-point range.
    NumericalLimit,
}

impl fmt::Display for StatsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCounts => "counts exceed the number of trials",
            Self::InvalidProbability => "probability parameters are outside their domain",
            Self::InvalidTournament => "expected a nonempty square wins matrix with zero diagonal",
            Self::NumericalLimit => "statistic exceeds numerical or iteration limits",
        })
    }
}

impl std::error::Error for StatsError {}

fn check_binomial(k: u32, n: u32, confidence: f64) -> Result<(), StatsError> {
    if k > n {
        Err(StatsError::InvalidCounts)
    } else if !(0.0 < confidence && confidence < 1.0) {
        Err(StatsError::InvalidProbability)
    } else {
        Ok(())
    }
}

pub(crate) const PHI_ZERO: f64 = 0.3989422804014327;

// Integral of the standard normal density from 0 to z, for |z| < 2.
pub(crate) fn normal_half_mass(z: f64) -> f64 {
    let mut term = z;
    let mut integral = z;
    for k in 1..32 {
        term *= -0.5 * z * z / f64::from(k);
        integral += term / f64::from(2 * k + 1);
    }
    PHI_ZERO * integral
}

// Upper tail for z >= 2. Laplace's continued fraction converges faster as z grows.
pub(crate) fn normal_upper_tail(z: f64) -> f64 {
    let mut denominator = z;
    let depth = if z > 10.0 { 16 } else { 144 };
    for k in (1..=depth).rev() {
        denominator = z + f64::from(k) / denominator;
    }
    PHI_ZERO * (-0.5 * z * z).exp() / denominator
}

// Invert the central normal mass. Below z=2 integrate the Taylor series of
// exp(-x²/2). Above it compute the small tail directly with Laplace's continued
// fraction for the Mills ratio. z=9 brackets every representable confidence.
pub(crate) fn normal_critical(confidence: f64) -> f64 {
    let tail = 0.5 * (1.0 - confidence);
    if confidence < 1e-8 {
        return confidence / (2.0 * PHI_ZERO);
    }
    let (mut lo, mut hi) = (0.0, 9.0);
    for _ in 0..60 {
        let z = (lo + hi) * 0.5;
        let below = if z < 2.0 {
            2.0 * normal_half_mass(z) < confidence
        } else {
            normal_upper_tail(z) > tail
        };
        if below {
            lo = z
        } else {
            hi = z
        }
    }
    0.5 * (lo + hi)
}

/// Wilson score bounds. With continuity correction the two score equations use
/// counts k − 1/2 and k + 1/2 respectively. Zero trials give the whole unit interval.
pub fn wilson_interval(
    k: u32,
    n: u32,
    confidence: f64,
    continuity_correction: bool,
) -> Result<(f64, f64), StatsError> {
    check_binomial(k, n, confidence)?;
    if n == 0 {
        return Ok((0.0, 1.0));
    }
    let z = normal_critical(confidence);
    let lower = |count: u32| {
        if count == 0 {
            return 0.0;
        }
        let count = f64::from(count) - if continuity_correction { 0.5 } else { 0.0 };
        let p = count / f64::from(n);
        // Rationalized smaller root of (count - n*p0)² = z²*n*p0*(1-p0).
        let root = z * (z * z + 4.0 * count * (1.0 - p)).sqrt();
        p * (2.0 * count / (2.0 * count + z * z + root))
    };
    let proportion = f64::from(k) / f64::from(n);
    Ok((lower(k), (1.0 - lower(n - k)).max(proportion)))
}

// Stirling's remainder log Γ(x) - ((x-1/2)log(x) - x + log(2π)/2).
// The small-shape branch uses Lanczos (g=7). All callers have x >= 1.
fn gamma_remainder(x: f64) -> f64 {
    if x >= 16.0 {
        let r = 1.0 / (x * x);
        return (1.0 / 12.0
            + r * (-1.0 / 360.0 + r * (1.0 / 1260.0 + r * (-1.0 / 1680.0 + r / 1188.0))))
            / x;
    }
    const COEFFICIENTS: [f64; 8] = [
        676.5203681218851,
        -1259.1392167224028,
        771.3234287776531,
        -176.6150291621406,
        12.507343278686905,
        -0.13857109526572012,
        9.984369578019572e-6,
        1.5056327351493116e-7,
    ];
    let mut series = 0.9999999999998099;
    for (i, c) in COEFFICIENTS.iter().enumerate() {
        series += c / (x + i as f64);
    }
    (x - 0.5) * (6.5 / x).ln_1p() - 6.5 + series.ln()
}

// log(1+r)-r with the linear term analytically removed near the mode.
// ratio is an independently calculated 1+r, preserving tiny tail arguments.
fn log_deviance(r: f64, ratio: f64) -> f64 {
    if r.abs() > 0.125 {
        return ratio.ln() - r;
    }
    let mut power = -r * r;
    let mut sum = power / 2.0;
    for i in 3..24 {
        power *= -r;
        sum += power / f64::from(i);
    }
    sum
}

fn beta_inc(a: f64, b: f64, x: f64) -> Result<f64, StatsError> {
    if x == 0.0 || x == 1.0 {
        return Ok(x);
    }
    // Evaluate the fraction on its fast-converging side (NIST DLMF §8.17(v)).
    let reflect = x > (a + 1.0) / (a + b + 2.0);
    let (a, b, x, y) = if reflect {
        (b, a, 1.0 - x, x)
    } else {
        (a, b, x, 1.0 - x)
    };
    let total = a + b;
    let diff = x.mul_add(total, -a);
    let log_front = a * log_deviance(diff / a, x * (total / a))
        + b * log_deviance(-diff / b, y * (total / b))
        + 0.5 * (a * (b / total) / (2.0 * std::f64::consts::PI)).ln()
        + gamma_remainder(total)
        - gamma_remainder(a)
        - gamma_remainder(b);

    // Modified Lentz evaluation of the alternating even and odd coefficients.
    fn nonzero(x: f64) -> f64 {
        if x.abs() < 1e-300 {
            1e-300_f64.copysign(x)
        } else {
            x
        }
    }
    let mut c = 1.0;
    let mut d = 1.0 / nonzero(1.0 - total * x / (a + 1.0));
    let mut fraction = d;
    for i in 1..=20_000 {
        let m = f64::from(i);
        let t = a + 2.0 * m;
        let even = m * (b - m) * x / ((t - 1.0) * t);
        let odd = -(a + m) * (total + m) * x / (t * (t + 1.0));
        for coeff in [even, odd] {
            d = 1.0 / nonzero(1.0 + coeff * d);
            c = nonzero(1.0 + coeff / c);
            let factor = c * d;
            fraction *= factor;
        }
        if (c * d - 1.0).abs() <= 4.0 * f64::EPSILON {
            let tail = log_front.exp() * (fraction / a);
            return Ok(if reflect { 1.0 - tail } else { tail });
        }
    }
    Err(StatsError::NumericalLimit)
}

fn beta_quantile(a: f64, b: f64, tail: f64) -> Result<f64, StatsError> {
    if a == 1.0 {
        return Ok(-((-tail).ln_1p() / b).exp_m1());
    }
    if b == 1.0 {
        return Ok((tail.ln() / a).exp());
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..160 {
        let mid = 0.5 * (lo + hi);
        if mid == lo || mid == hi {
            return Ok(mid);
        }
        if beta_inc(a, b, mid)? < tail {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Err(StatsError::NumericalLimit)
}

/// Equal-tailed Clopper–Pearson interval obtained by inverting exact binomial
/// tails. Coverage is at least `confidence`. Zero trials give [0, 1].
pub fn clopper_pearson_interval(k: u32, n: u32, confidence: f64) -> Result<(f64, f64), StatsError> {
    check_binomial(k, n, confidence)?;
    if n == 0 {
        return Ok((0.0, 1.0));
    }
    let tail = 0.5 * (1.0 - confidence);
    if k == 0 {
        return Ok((0.0, -(tail.ln() / f64::from(n)).exp_m1()));
    }
    if k == n {
        return Ok(((tail.ln() / f64::from(n)).exp(), 1.0));
    }
    let a = f64::from(k);
    let b = f64::from(n - k);
    Ok((
        beta_quantile(a, b + 1.0, tail)?,
        1.0 - beta_quantile(b, a + 1.0, tail)?,
    ))
}

/// Unbiased pass@k from c successes in n trials, sampling k without replacement.
/// An empty draw has probability zero. Drawing more than n is undefined.
pub fn pass_at_k(n: u64, c: u64, k: u64) -> Result<f64, StatsError> {
    if c > n || k > n {
        return Err(StatsError::InvalidCounts);
    }
    if c == 0 || k == 0 {
        return Ok(0.0);
    }
    if n - c < k {
        return Ok(1.0);
    }
    // The miss probability is at most exp(-ck/n). Below half an ulp from
    // one, the correctly rounded hit probability is exactly one.
    if c as f64 * (k as f64 / n as f64) > 38.0 {
        return Ok(1.0);
    }
    // C(n-c,k)/C(n,k) is symmetric in c and k. Accumulate the shorter product.
    let excluded = c.max(k);
    if c.min(k) >= 65_536 {
        // Sum the same log product via the four log factorials. Collect
        // their linear and logarithmic terms before evaluation, so the three
        // log1p terms are O(ck/n) even when n approaches u64::MAX. The bound
        // above guarantees c/n and k/n < 38/65536 here, hence spare > 0.
        let spare = (n - c - k) as f64;
        let (n, c, k) = (n as f64, c as f64, k as f64);
        let log_miss = (spare + 0.5) * ((c / n) * (k / spare)).ln_1p()
            + c * (-k / n).ln_1p()
            + k * (-c / n).ln_1p()
            + (gamma_remainder(n - c) - gamma_remainder(n))
            + (gamma_remainder(n - k) - gamma_remainder(spare));
        return Ok(-log_miss.exp_m1());
    }
    let mut log_miss = 0.0;
    let mut compensation = 0.0;
    for i in 0..c.min(k) {
        let pool = n - i;
        let term = if excluded <= pool / 2 {
            (-(excluded as f64 / pool as f64)).ln_1p()
        } else {
            ((pool - excluded) as f64 / pool as f64).ln()
        };
        let adjusted = term - compensation;
        let next = log_miss + adjusted;
        compensation = (next - log_miss) - adjusted;
        log_miss = next;
    }
    Ok(-log_miss.exp_m1())
}

/// Ratings are relative to the field mean, fixed at zero Elo.
#[derive(Debug, Clone)]
pub struct BradleyTerryFit {
    pub ratings: Vec<f64>,
    /// Marginal standard errors in Elo, from the inverse prior-augmented Fisher
    /// information under the same mean-zero constraint as the ratings.
    pub standard_errors: Vec<f64>,
    /// Entry [i][j] estimates P(i beats j), with 0.5 on the diagonal.
    pub win_probabilities: Vec<Vec<f64>>,
}

// Ground the last model and factor the Fisher graph Laplacian as L D Lᵀ.
// Eliminating a vertex adds positive conductances w_ik*w_jk/D_k to the
// remaining edges. This avoids subtracting nearly equal diagonal entries.
struct FisherFactor {
    edges: Vec<Vec<f64>>,
    pivots: Vec<f64>,
}

impl FisherFactor {
    fn new(mut edges: Vec<Vec<f64>>) -> Self {
        let n = edges.len();
        let mut pivots = Vec::with_capacity(n - 1);
        for k in 0..n - 1 {
            let pivot = edges[k][k + 1..].iter().sum::<f64>();
            pivots.push(pivot);
            for i in k + 1..n {
                let weight = edges[k][i] / pivot;
                for j in i + 1..n {
                    edges[i][j] += weight * edges[k][j];
                }
                edges[k][i] = weight;
            }
        }
        Self { edges, pivots }
    }

    fn forward(&self, rhs: &mut [f64]) {
        for k in 0..rhs.len() {
            for j in k + 1..rhs.len() {
                rhs[j] += self.edges[k][j] * rhs[k];
            }
        }
    }

    fn solve(&self, mut rhs: Vec<f64>) -> Vec<f64> {
        self.forward(&mut rhs);
        for k in (0..rhs.len()).rev() {
            rhs[k] /= self.pivots[k];
            for j in k + 1..rhs.len() {
                rhs[k] += self.edges[k][j] * rhs[j];
            }
        }
        rhs.push(0.0); // grounded coordinate
        rhs
    }

    fn centered_variance(&self, model: usize) -> f64 {
        // For contrast v=e_i-1/n, vᵀ I⁻¹ v = ||D^(-1/2) L⁻¹ v||².
        let mut contrast = vec![-1.0 / self.edges.len() as f64; self.pivots.len()];
        if model < contrast.len() {
            contrast[model] += 1.0;
        }
        self.forward(&mut contrast);
        contrast
            .iter()
            .zip(&self.pivots)
            .map(|(x, d)| x * x / d)
            .sum()
    }
}

/// Fit a regularized Bradley–Terry model to `wins[i][j]` decisive victories of i over j.
/// One pseudo-win in each direction per unordered pair gives a unique mean-zero
/// estimate even for undefeated or unobserved players. This is penalized maximum
/// likelihood with log-prior Σ log(pᵢⱼ pⱼᵢ). Each iteration maximizes a tangent
/// lower bound on the log likelihood along the Fisher scoring direction.
pub fn bradley_terry_fit(wins: &[Vec<u64>]) -> Result<BradleyTerryFit, StatsError> {
    let n = wins.len();
    if n == 0
        || wins
            .iter()
            .enumerate()
            .any(|(i, row)| row.len() != n || row[i] != 0)
    {
        return Err(StatsError::InvalidTournament);
    }
    let mut theta = vec![0.0_f64; n];
    for _ in 0..256 {
        let mut probability = vec![vec![0.5; n]; n];
        let mut edges = vec![vec![0.0; n]; n];
        let mut score = vec![0.0; n];
        for i in 0..n {
            for j in i + 1..n {
                let gap = theta[i] - theta[j];
                let odds = (-gap.abs()).exp();
                let (p, q) = if gap >= 0.0 { (1.0, odds) } else { (odds, 1.0) };
                let (p, q) = (p / (1.0 + odds), q / (1.0 + odds));
                probability[i][j] = p;
                probability[j][i] = q;
                let (w, l) = (wins[i][j] as f64, wins[j][i] as f64);
                let residual = (w * q - l * p) + (q - p);
                score[i] += residual;
                score[j] -= residual;
                edges[i][j] = (w + l + 2.0) * p * q;
            }
        }
        let info = FisherFactor::new(edges);
        score.pop();
        let direction = info.solve(score);
        let max = direction.iter().copied().fold(0.0, f64::max);
        let min = direction.iter().copied().fold(0.0, f64::min);
        let range = max - min;
        if !direction.iter().all(|d| d.is_finite()) {
            return Err(StatsError::NumericalLimit);
        }
        if range <= 1e-11 {
            let scale = 400.0 / std::f64::consts::LN_10;
            let mean = theta.iter().sum::<f64>() / n as f64;
            return Ok(BradleyTerryFit {
                ratings: theta.iter().map(|t| (t - mean) * scale).collect(),
                standard_errors: (0..n)
                    .map(|i| info.centered_variance(i).sqrt() * scale)
                    .collect(),
                win_probabilities: probability,
            });
        }
        // |d log(pq)/d log-odds| <= 1. At distance t along direction d,
        // curvature is therefore <= exp(t*range) dᵀ I d. Integrating twice
        // gives a global minorizer with derivative dᵀ I d (1-expm1(t*range)/range).
        let step = range.ln_1p() / range;
        for (t, d) in theta.iter_mut().zip(direction) {
            *t += step * d;
        }
    }
    Err(StatsError::NumericalLimit)
}

/// First-boundary decision for H0: p ≤ p0 versus H1: p ≥ p1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SprtDecision {
    AcceptH1,
    AcceptH0,
    Continue,
}

impl SprtDecision {
    /// Equivalent name for the upper-bound decision.
    #[allow(non_upper_case_globals)]
    pub const RejectH0: Self = Self::AcceptH1;
}

#[derive(Debug, Clone, Copy)]
pub struct SprtResult {
    pub decision: SprtDecision,
    pub log_likelihood_ratio: f64,
    successes: u32,
    failures: u32,
    win: f64,
    loss: f64,
    lower: f64,
    upper: f64,
}

// log((base + gap)/base) without losing adjacent probabilities or overflowing
// the ratio when base is subnormal.
fn log_ratio(gap: f64, base: f64) -> f64 {
    let ratio = gap / base;
    if ratio.is_finite() {
        ratio.ln_1p()
    } else {
        (base + gap).ln() - base.ln()
    }
}

fn bernoulli_llr(successes: f64, failures: f64, win: f64, loss: f64) -> f64 {
    // Restore the rounding error of the failure term when the terms cancel.
    let failed = failures * loss;
    successes.mul_add(win, failed) + failures.mul_add(loss, -failed)
}

/// Evaluate Wald's Bernoulli log likelihood ratio at cumulative counts. Call
/// after each new observation and stop on the first boundary crossing. Requires
/// 0 < p0 < p1 < 1 and positive nominal error rates with alpha + beta < 1.
/// Classical Wald thresholds allow discrete overshoot, so realized errors can
/// differ from their nominal values. See [`SprtResult::expected_remaining_samples`].
pub fn evaluate_sprt(
    successes: u32,
    trials: u32,
    p0: f64,
    p1: f64,
    alpha: f64,
    beta: f64,
) -> Result<SprtResult, StatsError> {
    if successes > trials {
        return Err(StatsError::InvalidCounts);
    }
    let slack = (1.0 - alpha.max(beta)) - alpha.min(beta);
    if !(0.0 < p0 && p0 < p1 && p1 < 1.0 && 0.0 < alpha && 0.0 < beta && slack > 0.0) {
        return Err(StatsError::InvalidProbability);
    }
    let delta = p1 - p0;
    let win = log_ratio(delta, p0);
    let loss = -log_ratio(delta, 1.0 - p1);
    let lower = -log_ratio(slack, beta);
    let upper = log_ratio(slack, alpha);
    let failures = trials - successes;
    let llr = bernoulli_llr(f64::from(successes), f64::from(failures), win, loss);
    let decision = if llr >= upper {
        SprtDecision::AcceptH1
    } else if llr <= lower {
        SprtDecision::AcceptH0
    } else {
        SprtDecision::Continue
    };
    Ok(SprtResult {
        decision,
        log_likelihood_ratio: llr,
        successes,
        failures,
        win,
        loss,
        lower,
        upper,
    })
}

impl SprtResult {
    /// Conditional mean number of additional observations given a specified future
    /// Bernoulli success probability p (e.g. p0 or p1). Zero after a decision.
    /// Propagates surviving binomial paths, including boundary overshoot, and sums
    /// P(T > t). The omitted tail is bounded by 1e-10 times the accumulated mean
    /// before floating-point roundoff. Very close hypotheses can exceed the
    /// four-million-state work budget, in which case this method returns an error.
    /// The decision and likelihood ratio can always be used independently.
    pub fn expected_remaining_samples(&self, p: f64) -> Result<f64, StatsError> {
        if !(0.0..=1.0).contains(&p) {
            return Err(StatsError::InvalidProbability);
        }
        if self.decision != SprtDecision::Continue {
            return Ok(0.0);
        }
        if p == 0.0 || p == 1.0 {
            let time = if p == 0.0 {
                (self.lower - self.log_likelihood_ratio) / self.loss
            } else {
                (self.upper - self.log_likelihood_ratio) / self.win
            };
            return if time.is_finite() {
                Ok(time.ceil().max(1.0))
            } else {
                Err(StatsError::NumericalLimit)
            };
        }
        // Uniform bound U on the remaining mean from ANY live state. Measure
        // distance from the boundary opposite the drift. Its squared distance
        // increases in expectation by at least E[step²] per live step and the
        // stopped square is bounded by (width + maximum overshoot)².
        let width = self.upper - self.lower;
        let extent = width + self.win.max(-self.loss);
        let second_moment = p * self.win.powi(2) + (1.0 - p) * self.loss.powi(2);
        let drift = p.mul_add(self.win, (1.0 - p) * self.loss);
        let bound = (extent.powi(2) / second_moment).min(extent / drift.abs());

        let mut mass = vec![1.0];
        let mut first = 0_u32; // extra successes represented by mass[0]
        let mut mean = 0.0;
        let mut work = 0;
        for t in 1_u32.. {
            work += mass.len();
            if work > 4_000_000 {
                return Err(StatsError::NumericalLimit);
            }
            let survival: f64 = mass.iter().sum();
            if survival == 0.0 || survival * bound <= 1e-10 * mean {
                return Ok(mean);
            }
            mean += survival;
            let state_llr = |k: u32| {
                bernoulli_llr(
                    f64::from(self.successes) + f64::from(k),
                    f64::from(self.failures) + f64::from(t - k),
                    self.win,
                    self.loss,
                )
            };
            // Each interior child lies between two surviving parents' LLRs.
            // Only the first and last children can cross a boundary.
            let mut start = first;
            let mut end = first + mass.len() as u32 + 1; // exclusive
            if state_llr(start) <= self.lower {
                start += 1;
            }
            if state_llr(end - 1) >= self.upper {
                end -= 1;
            }
            if start == end {
                return Ok(mean);
            }
            let mut next = Vec::with_capacity((end - start) as usize);
            for k in start..end {
                let i = (k - first) as usize;
                let stay = mass.get(i).copied().unwrap_or(0.0);
                let rise = i.checked_sub(1).map_or(0.0, |j| mass[j]);
                next.push(p.mul_add(rise, (1.0 - p) * stay));
            }
            first = start;
            mass = next;
        }
        Err(StatsError::NumericalLimit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaussian_critical_values() {
        for (level, expected) in [
            (0.5, 0.6744897501960817),
            (0.95, 1.959963984540054),
            (0.99, 2.5758293035489004),
            (0.999999, 4.8916384756929325),
        ] {
            assert!((normal_critical(level) - expected).abs() < 2e-13);
        }
    }

    #[test]
    fn incomplete_beta_matches_polynomial_and_reference_values() {
        for x in [0.0, 0.001, 0.1, 0.5, 0.99, 1.0] {
            assert!((beta_inc(2.0, 2.0, x).unwrap() - x * x * (3.0 - 2.0 * x)).abs() < 2e-14);
        }
        // Independent scipy.special.betainc reference values.
        for (a, b, x, expected) in [
            (79.0, 183.0, 0.22, 0.0011626499760203533),
            (10000.0, 10000.0, 0.501, 0.6113500478574172),
            (2.5, 7.5, 0.4, 0.8629633280459477),
        ] {
            assert!((beta_inc(a, b, x).unwrap() - expected).abs() < 1e-12);
        }
    }

    #[test]
    fn two_player_fisher_information() {
        let fit = bradley_terry_fit(&[vec![0, 15], vec![3, 0]]).unwrap();
        let scale = 400.0 / std::f64::consts::LN_10;
        let se = scale * 0.5 * (1.0_f64 / 16.0 + 1.0 / 4.0).sqrt();
        assert!((fit.ratings[0] - scale * 4.0_f64.ln() / 2.0).abs() < 1e-8);
        for x in fit.standard_errors {
            assert!((x - se).abs() < 1e-9);
        }
        assert!((fit.win_probabilities[0][1] - 0.8).abs() < 1e-12);
    }

    #[test]
    fn sprt_lattice_stopping_time() {
        // Steps ±log(3), barriers ±log(19): the walk exits at ±3 steps.
        for (k, n, start) in [(0, 0, 0_i32), (1, 1, 1), (0, 2, -2)] {
            let state = evaluate_sprt(k, n, 0.25, 0.75, 0.05, 0.05).unwrap();
            assert_eq!(state.decision, SprtDecision::Continue);
            for p in [0.0_f64, 0.25, 0.5, 0.75, 1.0] {
                let exact = match p {
                    0.0 => f64::from(3 + start),
                    1.0 => f64::from(3 - start),
                    0.5 => f64::from(9 - start * start),
                    _ => {
                        let odds = (1.0 - p) / p;
                        let hit_upper = (1.0 - odds.powi(start + 3)) / (1.0 - odds.powi(6));
                        (6.0 * hit_upper - f64::from(start + 3)) / (2.0 * p - 1.0)
                    }
                };
                assert!((state.expected_remaining_samples(p).unwrap() - exact).abs() < 1e-9);
            }
        }
    }
}
