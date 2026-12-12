// SPDX-License-Identifier: Apache-2.0
//! TrueSkill inference, prediction and two-team balancing.
//!
//! Use finite ratings with positive standard deviations, positive performance
//! noise, nonnegative dynamics and a draw probability in [0, 1). Teams must
//! be nonempty. Predictions use current skills. Updates first add one step
//! of independent skill drift, including for partial participants.

use std::f64::consts::SQRT_2;

const DENSITY: f64 = 0.3989422804014327;

/// Standard normal density.
pub fn norm_pdf(x: f64) -> f64 {
    DENSITY * (-0.5 * x * x).exp()
}

fn horner(x: f64, coefficients: &[f64]) -> f64 {
    coefficients.iter().fold(0., |p, &a| p.mul_add(x, a))
}

/// Cody's CALERF rational approximations for erfc(x / sqrt(2)), x >= 0.
/// Keep the exponential in the original coordinates to preserve tail accuracy.
fn erfc_scaled_argument(x: f64) -> f64 {
    let y = x / SQRT_2;
    if y <= 0.46875 {
        let s = y * y;
        let p = horner(
            s,
            &[
                0.18577770618460315,
                3.1611237438705655,
                113.86415415105016,
                377.485237685302,
                3209.3775891384694,
            ],
        );
        let q = horner(
            s,
            &[
                1.,
                23.60129095234412,
                244.02463793444417,
                1282.6165260773723,
                2844.236833439171,
            ],
        );
        return 1. - y * p / q;
    }
    if x >= 39. {
        return 0.;
    }
    let rational = if y <= 4. {
        let p = horner(
            y,
            &[
                2.1531153547440385e-8,
                0.5641884969886701,
                8.883149794388376,
                66.11919063714163,
                298.6351381974001,
                881.952221241769,
                1712.0476126340706,
                2051.0783778260715,
                1230.3393547979972,
            ],
        );
        let q = horner(
            y,
            &[
                1.,
                15.744926110709835,
                117.6939508913125,
                537.1811018620099,
                1621.3895745666902,
                3290.7992357334597,
                4362.619090143247,
                3439.3676741437216,
                1230.3393548037495,
            ],
        );
        p / q
    } else {
        let s = 1. / (y * y);
        let p = horner(
            s,
            &[
                0.016315387137302098,
                0.30532663496123236,
                0.36034489994980444,
                0.12578172611122925,
                0.01608378514874228,
                0.0006587491615298378,
            ],
        );
        let q = horner(
            s,
            &[
                1.,
                2.568520192289822,
                1.8729528499234604,
                0.5279051029514284,
                0.06051834131244132,
                0.0023352049762686918,
            ],
        );
        (0.5641895835477563 - s * p / q) / y
    };
    let hi = (x * 16.).floor() / 16.;
    rational * (-0.5 * hi * hi).exp() * (-0.5 * (x - hi) * (x + hi)).exp()
}

/// Standard normal survival probability, evaluated without upper-tail subtraction.
pub fn norm_sf(x: f64) -> f64 {
    let tail = 0.5 * erfc_scaled_argument(x.abs());
    if x < 0. {
        1. - tail
    } else {
        tail
    }
}

/// Standard normal cumulative probability.
pub fn norm_cdf(x: f64) -> f64 {
    norm_sf(-x)
}

/// Acklam's inverse normal with a Halley step in the smaller tail.
/// Endpoints map to infinities and out-of-domain arguments to NaN.
pub fn norm_inv_cdf(p: f64) -> f64 {
    if !(0.0..=1.0).contains(&p) {
        return f64::NAN;
    }
    let u = p.min(1. - p);
    if u == 0. {
        return if p == 0. {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let mut x = if u < 0.02425 {
        let q = (-2. * u.ln()).sqrt();
        -horner(
            q,
            &[
                -0.007784894002430293,
                -0.3223964580411365,
                -2.400758277161838,
                -2.549732539343734,
                4.374664141464968,
                2.938163982698783,
            ],
        ) / horner(
            q,
            &[
                0.007784695709041462,
                0.3224671290700398,
                2.445134137142996,
                3.754408661907416,
                1.,
            ],
        )
    } else {
        let q = 0.5 - u;
        let r = q * q;
        q * horner(
            r,
            &[
                -39.69683028665376,
                220.9460984245205,
                -275.9285104469687,
                138.357751867269,
                -30.66479806614716,
                2.506628277459239,
            ],
        ) / horner(
            r,
            &[
                -54.47609879822406,
                161.5858368580409,
                -155.6989798598866,
                66.80131188771972,
                -13.28068155288572,
                1.,
            ],
        )
    };
    if u < f64::MIN_POSITIVE {
        // A subnormal probability may have only one significant bit.
        let hazard = inv_mills_ratio(-x);
        x += (DENSITY.ln() - 0.5 * x * x - hazard.ln() - u.ln()) / hazard;
    } else {
        let step = (norm_sf(x) - u) / norm_pdf(x);
        x += step / (1. - 0.5 * x * step);
    }
    if p < 0.5 {
        -x
    } else {
        x
    }
}

/// Modified Lentz evaluation of the tail of Laplace's fraction.
/// All denominators exceed six, so no small-denominator guard is needed.
/// The inverse Mills ratio is x + tail, and Mills' ratio is its reciprocal.
fn laplace_tail(x: f64) -> f64 {
    let mut f = x;
    let mut c = x;
    let mut d = 0.;
    for n in 2..=128 {
        let a = f64::from(n);
        d = 1. / (x + a * d);
        c = x + a / c;
        let delta = c * d;
        f *= delta;
        if (delta - 1.).abs() <= f64::EPSILON {
            break;
        }
    }
    1. / f
}

fn win_moments(z: f64) -> (f64, f64) {
    if z < -6. {
        let residual = laplace_tail(-z);
        let v = -z + residual;
        (v, (v * residual).min(1. - f64::EPSILON / 2.))
    } else {
        let v = norm_pdf(z) / norm_cdf(z);
        (v, v * (v + z))
    }
}

/// Density divided by cumulative probability.
pub fn inv_mills_ratio(z: f64) -> f64 {
    win_moments(z).0
}
/// Standardized mean correction for a win.
pub fn v_win(t: f64, draw_margin: f64) -> f64 {
    inv_mills_ratio(t - draw_margin)
}
/// Fraction of variance removed by a win.
pub fn w_win(t: f64, draw_margin: f64) -> f64 {
    win_moments(t - draw_margin).1
}

/// Integrate the power series of exp(-t e u - e² u²/2) on [-1,1].
/// Used only when its exponent is small, avoiding subtraction of nearly
/// identical endpoint densities and probabilities in narrow draws.
fn narrow_draw(t: f64, e: f64) -> (f64, f64) {
    let (mut prev, mut coeff) = (0., 1.);
    let (mut mass, mut first, mut second) = (1., 0., 1. / 3.);
    for n in 1..=32 {
        let k = f64::from(n);
        (prev, coeff) = (coeff, (-t * e * coeff - e * e * prev) / k);
        if n % 2 == 0 {
            mass += coeff / (k + 1.);
            second += coeff / (k + 3.);
        } else {
            first += coeff / (k + 2.);
        }
    }
    let mean = first / mass;
    (t + e * mean, 1. - e * e * (second / mass - mean * mean))
}

fn draw_moments(t: f64, e: f64) -> (f64, f64) {
    let x = t.abs();
    let a = x - e;
    let b = x + e;
    let (mean, w) = if e * (x + 0.5 * e) <= 0.5 {
        narrow_draw(x, e)
    } else if a > 6. {
        // q is SF(b)/SF(a). Scale out phi(a) before taking differences.
        let ra = laplace_tail(a);
        let rb = laplace_tail(b);
        let ratio = (-2. * x * e).exp();
        let q = ratio * ((a + ra) / (b + rb));
        let shift = (ra - q * (2. * e + rb)) / (1. - q);
        let mean = a + shift;
        (mean, mean * shift + 2. * e * ratio * (a + ra) / (1. - q))
    } else {
        let mass = norm_sf(a) - norm_sf(b);
        let lower = norm_pdf(a) / mass;
        let upper = norm_pdf(b) / mass;
        let mean = lower - upper;
        (mean, mean * mean - a * lower + b * upper)
    };
    (mean.copysign(-t), w.clamp(f64::MIN_POSITIVE, 1.))
}

/// Signed standardized mean correction for a draw. Zero margin uses the
/// limiting point observation.
pub fn v_draw(t: f64, draw_margin: f64) -> f64 {
    draw_moments(t, draw_margin).0
}
/// Fraction of variance removed by a draw.
pub fn w_draw(t: f64, draw_margin: f64) -> f64 {
    draw_moments(t, draw_margin).1
}

/// Performance difference corresponding to the configured chance of a
/// draw between teams of equal, known skill.
pub fn draw_margin(draw_probability: f64, beta: f64, total_weight_sq: f64) -> f64 {
    -norm_inv_cdf(0.5 * (1. - draw_probability)) * beta * total_weight_sq.sqrt()
}

/// Skill prior, performance noise, per-match dynamics and draw calibration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrueSkillEnv {
    pub mu: f64,
    pub sigma: f64,
    pub beta: f64,
    pub tau: f64,
    pub draw_probability: f64,
}

impl Default for TrueSkillEnv {
    fn default() -> Self {
        Self {
            mu: 25.,
            sigma: 25. / 3.,
            beta: 25. / 6.,
            tau: 25. / 300.,
            draw_probability: 0.1,
        }
    }
}

/// Gaussian skill belief.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkillRating {
    pub mu: f64,
    pub sigma: f64,
}

impl SkillRating {
    pub fn conservative_rating(self, k: f64) -> f64 {
        self.mu - k * self.sigma
    }
    pub fn variance(self) -> f64 {
        self.sigma * self.sigma
    }
    pub fn precision(self) -> f64 {
        1. / self.variance()
    }
    pub fn precision_mean(self) -> f64 {
        self.mu * self.precision()
    }
}

impl TrueSkillEnv {
    /// Initial skill for a new player.
    pub fn initial_rating(self) -> SkillRating {
        SkillRating {
            mu: self.mu,
            sigma: self.sigma,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    WinA,
    WinB,
    Draw,
}

/// A plain rating plays the entire match. A pair supplies an explicit
/// participation weight in (0, 1].
pub trait TeamMember {
    fn weighted_rating(&self) -> (SkillRating, f64);
}

impl TeamMember for SkillRating {
    fn weighted_rating(&self) -> (SkillRating, f64) {
        (*self, 1.)
    }
}
impl TeamMember for (SkillRating, f64) {
    fn weighted_rating(&self) -> (SkillRating, f64) {
        *self
    }
}

#[derive(Clone, Copy)]
struct Gaussian {
    mean: f64,
    var: f64,
}

#[derive(Clone, Copy)]
struct Team {
    perf: Gaussian,
    weight_sq: f64,
}

fn performance(players: &[impl TeamMember], env: &TrueSkillEnv, drift: f64) -> Team {
    assert!(!players.is_empty());
    let mut mean = 0.;
    let mut var = 0.;
    let mut weight_sq = 0.;
    for player in players {
        let (r, w) = player.weighted_rating();
        assert!(w > 0. && w <= 1.);
        mean += w * r.mu;
        weight_sq += w * w;
        var += w * w * (r.variance() + drift * drift + env.beta * env.beta);
    }
    Team {
        perf: Gaussian { mean, var },
        weight_sq,
    }
}

fn margin(a: Team, b: Team, env: &TrueSkillEnv) -> f64 {
    draw_margin(env.draw_probability, env.beta, a.weight_sq + b.weight_sq)
}

/// Project a team posterior back through the weighted performance sum.
/// Cov(skill_i, team) = weight_i * dynamic_variance_i.
fn project(
    players: &[impl TeamMember],
    prior: Gaussian,
    post: Gaussian,
    tau: f64,
) -> Vec<SkillRating> {
    players
        .iter()
        .map(|p| {
            let (r, w) = p.weighted_rating();
            let var = r.variance() + tau * tau;
            let gain = w * var / prior.var;
            SkillRating {
                mu: r.mu + gain * (post.mean - prior.mean),
                sigma: (var + gain * gain * (post.var - prior.var)).max(0.).sqrt(),
            }
        })
        .collect()
}

/// Standardized difference moments conditional on an observed result.
fn observation(a: Gaussian, b: Gaussian, outcome: Outcome, epsilon: f64) -> (f64, f64) {
    let c = (a.var + b.var).sqrt();
    let t = (a.mean - b.mean) / c;
    let e = epsilon / c;
    match outcome {
        Outcome::WinA => win_moments(t - e),
        Outcome::WinB => {
            let (v, w) = win_moments(-t - e);
            (-v, w)
        }
        Outcome::Draw => draw_moments(t, e),
    }
}

/// Exact single-comparison posterior moments in input order.
pub fn update_two_teams(
    team_a: &[impl TeamMember],
    team_b: &[impl TeamMember],
    outcome: Outcome,
    env: &TrueSkillEnv,
) -> (Vec<SkillRating>, Vec<SkillRating>) {
    let a = performance(team_a, env, env.tau);
    let b = performance(team_b, env, env.tau);
    let (v, w) = observation(a.perf, b.perf, outcome, margin(a, b, env));
    let c = (a.perf.var + b.perf.var).sqrt();
    let posterior = |p: Gaussian, sign: f64| {
        let scale = p.var / c;
        Gaussian {
            mean: p.mean + sign * scale * v,
            var: p.var - scale * scale * w,
        }
    };
    (
        project(team_a, a.perf, posterior(a.perf, 1.), env.tau),
        project(team_b, b.perf, posterior(b.perf, -1.), env.tau),
    )
}

/// Update two individual skills.
pub fn update_1v1(
    a: SkillRating,
    b: SkillRating,
    outcome: Outcome,
    env: &TrueSkillEnv,
) -> (SkillRating, SkillRating) {
    let (left, right) = update_two_teams(&[a], &[b], outcome, env);
    (left[0], right[0])
}

/// Gaussian likelihood in natural coordinates. A zero message is neutral.
#[derive(Clone, Copy, Default)]
struct Message {
    precision: f64,
    linear: f64,
}

impl Message {
    fn apply(self, p: Gaussian) -> Gaussian {
        let var = 1. / (1. / p.var + self.precision);
        Gaussian {
            mean: p.mean + var * (self.linear - self.precision * p.mean),
            var,
        }
    }
}

/// Moment-match an adjacent comparison, then divide out the receiving
/// team's cavity. Algebraically cancel the prior precision before rounding.
fn send(target: Gaussian, other: Gaussian, result: Outcome, epsilon: f64) -> Message {
    let (v, w) = observation(target, other, result, epsilon);
    let total = target.var + other.var;
    let denom = other.var + target.var * (1. - w);
    Message {
        precision: w / denom,
        linear: (target.mean * w + total.sqrt() * v) / denom,
    }
}

/// Expectation propagation on the ranked chain. Lower ranks finish first.
/// Equal ranks draw against adjacent peers in stable input order. Both output
/// dimensions follow the input. Each sweep replaces both directed messages
/// on each edge, using only the other incoming message for each cavity.
///
/// Panics for fewer than two teams or failure to converge in 10,000 sweeps.
pub fn update_ranked_teams<P: TeamMember, T: AsRef<[P]>>(
    teams_with_ranks: &[(T, usize)],
    env: &TrueSkillEnv,
) -> Vec<Vec<SkillRating>> {
    let n = teams_with_ranks.len();
    assert!(n >= 2);
    let mut order: Vec<_> = (0..n).collect();
    order.sort_by_key(|&i| teams_with_ranks[i].1);
    let teams: Vec<_> = order
        .iter()
        .map(|&i| performance(teams_with_ranks[i].0.as_ref(), env, env.tau))
        .collect();
    let edges: Vec<_> = (0..n - 1)
        .map(|i| {
            let tied = teams_with_ranks[order[i]].1 == teams_with_ranks[order[i + 1]].1;
            (tied, margin(teams[i], teams[i + 1], env))
        })
        .collect();
    let mut left = vec![Message::default(); n];
    let mut right = left.clone();
    let mut beliefs: Vec<_> = teams.iter().map(|t| t.perf).collect();
    for _ in 0..10_000 {
        for forward in [true, false] {
            for j in 0..n - 1 {
                let i = if forward { j } else { n - 2 - j };
                let a = left[i].apply(teams[i].perf);
                let b = right[i + 1].apply(teams[i + 1].perf);
                let (tied, e) = edges[i];
                if forward {
                    left[i + 1] = send(b, a, if tied { Outcome::Draw } else { Outcome::WinB }, e);
                } else {
                    right[i] = send(a, b, if tied { Outcome::Draw } else { Outcome::WinA }, e);
                }
            }
        }
        let mut change = 0_f64;
        for i in 0..n {
            let post = right[i].apply(left[i].apply(teams[i].perf));
            change = change
                .max((post.mean - beliefs[i].mean).abs())
                .max((post.var.sqrt() - beliefs[i].var.sqrt()).abs());
            beliefs[i] = post;
        }
        if change < 1e-12 {
            let mut result = vec![Vec::new(); n];
            for (i, &idx) in order.iter().enumerate() {
                result[idx] = project(
                    teams_with_ranks[idx].0.as_ref(),
                    teams[i].perf,
                    beliefs[i],
                    env.tau,
                );
            }
            return result;
        }
    }
    panic!("ranked TrueSkill inference failed to converge")
}

/// Herbrich–Minka–Graepel quality, normalized by performance noise.
pub fn match_quality_teams(
    team_a: &[impl TeamMember],
    team_b: &[impl TeamMember],
    env: &TrueSkillEnv,
) -> f64 {
    let a = performance(team_a, env, 0.);
    let b = performance(team_b, env, 0.);
    let noise = env.beta * env.beta * (a.weight_sq + b.weight_sq);
    let var = a.perf.var + b.perf.var;
    let gap = a.perf.mean - b.perf.mean;
    (noise / var).sqrt() * (-0.5 * gap * gap / var).exp()
}

/// Quality of a head-to-head match.
pub fn match_quality_1v1(a: SkillRating, b: SkillRating, env: &TrueSkillEnv) -> f64 {
    match_quality_teams(&[a], &[b], env)
}

/// Return (A wins, draw, B wins) under the current performance distribution.
pub fn predict_outcome_probabilities(
    team_a: &[impl TeamMember],
    team_b: &[impl TeamMember],
    env: &TrueSkillEnv,
) -> (f64, f64, f64) {
    let a = performance(team_a, env, 0.);
    let b = performance(team_b, env, 0.);
    let c = (a.perf.var + b.perf.var).sqrt();
    let gap = a.perf.mean - b.perf.mean;
    let e = margin(a, b, env);
    let lo = norm_cdf((-gap.abs() - e) / c);
    let hi = norm_cdf((gap.abs() - e) / c);
    let draw = (norm_sf((gap.abs() - e) / c) - lo).max(0.);
    if gap >= 0. {
        (hi, draw, lo)
    } else {
        (lo, draw, hi)
    }
}

/// Sorted indices into the original pool, with predictions for that split.
#[derive(Clone, Debug, PartialEq)]
pub struct BalancedPartition {
    pub team_a_indices: Vec<usize>,
    pub team_b_indices: Vec<usize>,
    pub match_quality: f64,
    pub win_prob_a: f64,
    pub draw_prob: f64,
    pub win_prob_b: f64,
    /// Absolute difference between team skill sums.
    pub mean_gap: f64,
    pub exact_optimum: bool,
}

fn small_search(n: usize, k: usize) -> bool {
    let mut count = 1_u128;
    for i in 1..=k.min(n - k) {
        count = count * (n + 1 - i) as u128 / i as u128;
        if count > 200_000 {
            return false;
        }
    }
    true
}

fn complement(n: usize, indices: &[usize]) -> Vec<usize> {
    (0..n)
        .filter(|i| indices.binary_search(i).is_err())
        .collect()
}

fn exact_split(pool: &[SkillRating], k: usize, total: f64) -> Vec<usize> {
    let n = pool.len();
    let size = k.min(n - k);
    let mut choice: Vec<_> = (0..size).collect();
    let mut best = choice.clone();
    let mut minimum = f64::INFINITY;
    // Enumerate the smaller side lexicographically. Complementation
    // reverses the order, so keep the last equal minimum when choosing B.
    let start = usize::from(k == n - k);
    loop {
        let sum: f64 = choice.iter().map(|&i| pool[i].mu).sum();
        let gap = (2. * sum - total).abs();
        if gap < minimum || (gap == minimum && k > size) {
            best.clone_from(&choice);
            minimum = gap;
        }
        let Some(i) = (start..size).rev().find(|&i| choice[i] < n - size + i) else {
            break;
        };
        choice[i] += 1;
        for j in i + 1..size {
            choice[j] = choice[j - 1] + 1;
        }
    }
    if k == size {
        best
    } else {
        complement(n, &best)
    }
}

fn greedy_split(pool: &[SkillRating], k: usize) -> Vec<usize> {
    let n = pool.len();
    let mut order: Vec<_> = (0..n).collect();
    order.sort_by(|&i, &j| pool[j].mu.total_cmp(&pool[i].mu));
    let mut a = Vec::with_capacity(k);
    let mut b = Vec::with_capacity(n - k);
    let mut gap = 0.;
    for (pos, i) in order.into_iter().enumerate() {
        if b.len() == n - k || (a.len() < k && matches!(pos % 4, 0 | 3)) {
            a.push(i);
            gap += pool[i].mu;
        } else {
            b.push(i);
            gap -= pool[i].mu;
        }
    }
    loop {
        a.sort_unstable();
        b.sort_unstable();
        if k == n - k && a[0] != 0 {
            std::mem::swap(&mut a, &mut b);
            gap = -gap;
        }
        let mut next = None;
        let mut best = gap;
        for (i, &u) in a.iter().enumerate() {
            for (j, &v) in b.iter().enumerate() {
                let candidate = gap + 2. * (pool[v].mu - pool[u].mu);
                if candidate.abs() < best.abs() {
                    next = Some((i, j));
                    best = candidate;
                }
            }
        }
        let Some((i, j)) = next else { return a };
        std::mem::swap(&mut a[i], &mut b[j]);
        gap = best;
    }
}

/// Maximize quality for two nonempty teams of full participants. Both the
/// noise and total variance are fixed, so minimizing the absolute mean gap
/// suffices even for unequal sigmas. Search up to 200,000 combinations
/// exactly, otherwise seed in serpentine order and improve by pair swaps.
pub fn partition_balanced_teams(
    players: &[SkillRating],
    team_a_size: usize,
    env: &TrueSkillEnv,
) -> BalancedPartition {
    let n = players.len();
    assert!(team_a_size > 0 && team_a_size < n);
    let exact_optimum = small_search(n, team_a_size);
    let team_a_indices = if exact_optimum {
        exact_split(players, team_a_size, players.iter().map(|p| p.mu).sum())
    } else {
        greedy_split(players, team_a_size)
    };
    let team_b_indices = complement(n, &team_a_indices);
    let collect = |indices: &[usize]| indices.iter().map(|&i| players[i]).collect::<Vec<_>>();
    let a = collect(&team_a_indices);
    let b = collect(&team_b_indices);
    let (win_prob_a, draw_prob, win_prob_b) = predict_outcome_probabilities(&a, &b, env);
    let sum = |team: &[SkillRating]| team.iter().map(|p| p.mu).sum::<f64>();
    BalancedPartition {
        team_a_indices,
        team_b_indices,
        match_quality: match_quality_teams(&a, &b, env),
        win_prob_a,
        draw_prob,
        win_prob_b,
        mean_gap: (sum(&a) - sum(&b)).abs(),
        exact_optimum,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Outcome::*;

    fn rating(mu: f64, sigma: f64) -> SkillRating {
        SkillRating { mu, sigma }
    }
    fn close(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() < tol,
            "{actual:?} vs {expected:?}, tolerance {tol:e}"
        );
    }

    #[test]
    fn normal_reference_values() {
        close(norm_pdf(1.), 0.24197072451914337, 1e-16);
        close(norm_pdf(-2.), 0.05399096651318805, 1e-16);
        for (x, p) in [
            (0., 0.5),
            (0.25, 0.4012936743170763),
            (0.7, 0.24196365222307303),
            (1., 0.15865525393145705),
            (2., 0.02275013194817921),
            (6., 9.86587645037698e-10),
            (10., 7.619853024160525e-24),
        ] {
            close(norm_sf(x), p, p * 2e-15);
            assert_eq!(norm_sf(x), norm_cdf(-x));
            close(norm_sf(x) + norm_cdf(x), 1., 1e-15);
        }
    }

    #[test]
    fn inverse_round_trip() {
        for i in 1..10000 {
            let p = f64::from(i) / 10000.;
            close(norm_cdf(norm_inv_cdf(p)), p, 1e-15);
        }
        for x in [-35., -25., -10., -6., -2., -1., 0., 1., 2., 3.] {
            close(norm_inv_cdf(norm_cdf(x)), x, 1e-14);
        }
        close(norm_inv_cdf(0.975), 1.959963984540054, 1e-14);
        close(norm_inv_cdf(f64::from_bits(1)), -38.467405617144344, 1e-14);
    }

    #[test]
    fn inverse_endpoints() {
        assert_eq!(norm_inv_cdf(0.), f64::NEG_INFINITY);
        assert_eq!(norm_inv_cdf(1.), f64::INFINITY);
        assert!(norm_inv_cdf(-0.1).is_nan());
    }

    #[test]
    fn extreme_win_reference_moments() {
        // High-precision erfc references. The leading asymptotic terms
        // alone have errors of order 10/x^5 and 6/x^4, respectively.
        for (x, v, w) in [
            (10., 10.098093233962512, 0.9905546221743438),
            (25., 25.039873012057562, 0.9984151585296072),
            (50., 50.019984031905636, 0.999600956813196),
            (100., 100.00999800099926, 0.9999000599500517),
            (500., 500.0019999840003, 0.9999960000959968),
        ] {
            let ratio = inv_mills_ratio(-x);
            let weight = w_win(-x, 0.);
            assert_eq!(ratio, v_win(1. - x, 1.));
            assert!(ratio.is_finite() && ratio > 0. && weight > 0. && weight < 1.);
            close(ratio, v, 1e-14);
            close(weight, w, 2e-15);
            close(ratio, x + 1. / x - 2. / x.powi(3), 10. / x.powi(5) + 1e-13);
            close(weight, 1. - 1. / x.powi(2), 6. / x.powi(4) + 1e-15);
        }
    }

    #[test]
    fn win_at_fraction_boundary() {
        for x in [6., 6.000000000000001] {
            close(inv_mills_ratio(-x), 6.158482604544599, 1e-14);
            close(w_win(-x, 0.), 0.9760123632108332, 1e-13);
        }
        assert!(inv_mills_ratio(-1e200).is_finite());
    }

    #[test]
    fn draw_symmetry_and_bounds() {
        for t in [0., 0.25, 2., 6., 20., 50., 500.] {
            for e in [0., 1e-14, 0.01, 0.5, 2., 10., 100.] {
                assert_eq!(v_draw(-t, e), -v_draw(t, e));
                let w = w_draw(t, e);
                assert_eq!(w_draw(-t, e), w);
                assert!(w > 0. && w <= 1.);
                assert!(v_draw(t, e).is_finite());
            }
        }
    }

    #[test]
    fn draw_reference_moments() {
        for (t, v, w) in [
            (1., -0.9948078944228029, 0.9948186487634552),
            (20., -19.92339220043651, 0.997925143051387),
            (50., -49.89503311036396, 0.9995991904573672),
        ] {
            close(v_draw(t, 0.125), v, 1e-13);
            close(w_draw(t, 0.125), w, 1e-13);
        }
        assert_eq!(v_draw(50., 0.), -50.);
        assert_eq!(w_draw(50., 0.), 1.);
    }

    #[test]
    fn prior_and_margin() {
        let env = TrueSkillEnv::default();
        let r = env.initial_rating();
        close(r.conservative_rating(3.), 0., 1e-14);
        close(r.precision_mean() / r.precision(), 25., 1e-14);
        close(draw_margin(0.1, env.beta, 2.), 0.740466587452148, 1e-13);
    }

    #[test]
    fn opening_win() {
        let env = TrueSkillEnv::default();
        let r = env.initial_rating();
        let (a, b) = update_1v1(r, r, WinA, &env);
        close(a.mu, 29.395831692991514, 1e-11);
        close(a.sigma, 7.17147580700922, 1e-11);
        close(a.mu + b.mu, 50., 1e-14);
        assert_eq!((b, a), update_1v1(r, r, WinB, &env));
    }

    #[test]
    fn upset_moves_more() {
        let env = TrueSkillEnv::default();
        let (a, b) = (rating(30., 5.), rating(20., 5.));
        let win = update_1v1(a, b, WinA, &env).0;
        let loss = update_1v1(a, b, WinB, &env).0;
        assert!(win.mu > a.mu && a.mu - loss.mu > win.mu - a.mu);
    }

    #[test]
    fn draw_pulls_together() {
        let (a, b) = update_1v1(
            rating(30., 5.),
            rating(20., 5.),
            Draw,
            &TrueSkillEnv::default(),
        );
        assert!(a.mu < 30. && b.mu > 20. && a.mu > b.mu);
        assert!(a.sigma < 5. && b.sigma < 5.);
        close(a.mu + b.mu, 50., 1e-13);
    }

    #[test]
    fn symmetric_doubles() {
        let env = TrueSkillEnv::default();
        let r = env.initial_rating();
        let (a, b) = update_two_teams(&[r; 2], &[r; 2], WinA, &env);
        assert_eq!(a[0], a[1]);
        assert_eq!(b[0], b[1]);
        assert!(a[0].mu > r.mu && b[0].mu < r.mu);
        close(a[0].mu + b[0].mu, 50., 1e-13);
    }

    #[test]
    fn asymmetric_team_draw() {
        let env = TrueSkillEnv::default();
        let r = env.initial_rating();
        let (a, b) = update_two_teams(&[r; 2], &[r; 3], Draw, &env);
        assert_eq!((a.len(), b.len()), (2, 3));
        assert!(a.iter().all(|p| p.mu > 25. && p.sigma < r.sigma));
        assert!(b.iter().all(|p| p.mu < 25. && p.sigma < r.sigma));
    }

    #[test]
    fn partial_play_scales_covariance() {
        let env = TrueSkillEnv {
            tau: 2.,
            ..Default::default()
        };
        let r = rating(20., 4.);
        let (a, _) = update_two_teams(&[(r, 1.), (r, 0.5)], &[r], WinA, &env);
        close(a[0].mu - r.mu, 2. * (a[1].mu - r.mu), 1e-13);
        close(20. - a[0].variance(), 4. * (20. - a[1].variance()), 1e-13);
    }

    #[test]
    fn two_rank_ep_matches_closed_form() {
        let env = TrueSkillEnv::default();
        let a = vec![(rating(22., 4.), 0.6), (rating(20., 6.), 1.)];
        let b = vec![(rating(30., 5.), 1.)];
        for (rank, outcome) in [(0, WinA), (1, Draw), (2, WinB)] {
            let post = update_ranked_teams(&[(&a, rank), (&b, 1)], &env);
            let (left, right) = update_two_teams(&a, &b, outcome, &env);
            for (p, q) in post.iter().flatten().zip(left.iter().chain(&right)) {
                close(p.mu, q.mu, 1e-12);
                close(p.sigma, q.sigma, 1e-12);
            }
        }
    }

    #[test]
    fn ffa_restores_input_order() {
        let env = TrueSkillEnv::default();
        let r = [env.initial_rating()];
        let teams = [(r, 3), (r, 1), (r, 4), (r, 2)];
        let p = update_ranked_teams(&teams, &env);
        assert_eq!(p, update_ranked_teams(&teams, &env));
        assert!(p[1][0].mu > p[3][0].mu && p[3][0].mu > p[0][0].mu && p[0][0].mu > p[2][0].mu);
        close(p[1][0].mu + p[2][0].mu, 50., 1e-10);
        assert!(p
            .iter()
            .flatten()
            .all(|s| s.sigma > 0. && s.sigma < r[0].sigma));
    }

    #[test]
    fn tied_middle_ranks() {
        let env = TrueSkillEnv::default();
        let r = [env.initial_rating()];
        let p = update_ranked_teams(&[(r, 1), (r, 2), (r, 2), (r, 4)], &env);
        close(p[1][0].mu + p[2][0].mu, 50., 1e-10);
        close(p[1][0].sigma, p[2][0].sigma, 1e-10);
        assert!((p[1][0].mu - p[2][0].mu).abs() < 0.1);
        assert!(p[0][0].mu > 25. && p[3][0].mu < 25.);
    }

    #[test]
    fn quality_peak_and_monotonicity() {
        let env = TrueSkillEnv::default();
        let r = env.initial_rating();
        let q = |gap, sigma| match_quality_1v1(r, rating(r.mu + gap, sigma), &env);
        close(q(0., r.sigma), 1. / 5_f64.sqrt(), 1e-15);
        for i in 1..=25 {
            let x = f64::from(i);
            assert!(q(x, 4.) > 0. && q(x, 4.) < q(x - 1., 4.));
            assert!(q(0., x) <= 1. && q(0., x) > q(0., x + 1.));
        }
    }

    #[test]
    fn weighted_quality_formula() {
        let env = TrueSkillEnv {
            beta: 4.,
            ..Default::default()
        };
        let a = [(rating(30., 6.), 0.5), (rating(20., 3.), 1.)];
        let b = [rating(25., 5.)];
        let q = match_quality_teams(&a, &b, &env);
        assert_eq!(q, match_quality_teams(&b, &a, &env));
        // Noise = 36, skill variance = 9 + 9 + 25, gap = 10.
        close(q, (36_f64 / 79.).sqrt() * (-50_f64 / 79.).exp(), 1e-15);
    }

    #[test]
    fn outcome_probabilities_are_normalized() {
        let env = TrueSkillEnv::default();
        let a = [(rating(25., 4.), 0.8)];
        for mu in [-500., -30., 20., 30., 70., 500.] {
            let b = [rating(mu, 6.)];
            let (win, draw, loss) = predict_outcome_probabilities(&a, &b, &env);
            assert_eq!(
                (loss, draw, win),
                predict_outcome_probabilities(&b, &a, &env)
            );
            assert!(win >= 0. && draw >= 0. && loss >= 0.);
            close(win + draw + loss, 1., 1e-15);
        }
    }

    #[test]
    fn known_equal_skills_recover_draw_prior() {
        let env = TrueSkillEnv::default();
        let team = [rating(25., 1e-10); 2];
        let (win, draw, loss) = predict_outcome_probabilities(&team, &team, &env);
        assert_eq!(win, loss);
        close(draw, env.draw_probability, 1e-15);
    }

    fn check_optimum(k: usize, unequal: bool) {
        let env = TrueSkillEnv::default();
        let pool: Vec<_> = [10., 16., 18., 20., 23., 29., 31., 33.]
            .into_iter()
            .enumerate()
            .map(|(i, mu)| rating(mu, if unequal { 1. + i as f64 } else { 5. }))
            .collect();
        let split = partition_balanced_teams(&pool, k, &env);
        assert!(split.exact_optimum);
        let mut best = 0_f64;
        for mask in 0_u32..256 {
            if mask.count_ones() as usize != k {
                continue;
            }
            let mut a = Vec::new();
            let mut b = Vec::new();
            for (i, &r) in pool.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    a.push(r);
                } else {
                    b.push(r);
                }
            }
            best = best.max(match_quality_teams(&a, &b, &env));
        }
        close(split.match_quality, best, 1e-14);
        assert_eq!(split.team_a_indices.len(), k);
        assert_eq!(split.team_b_indices.len(), 8 - k);
    }

    #[test]
    fn balanced_four_vs_four() {
        check_optimum(4, false);
    }
    #[test]
    fn balanced_three_vs_five() {
        check_optimum(3, false);
    }
    #[test]
    fn unequal_skill_uncertainties() {
        check_optimum(4, true);
        check_optimum(5, true);
    }

    #[test]
    fn canonical_equal_quality() {
        let env = TrueSkillEnv::default();
        for k in [3, 4, 5] {
            let split = partition_balanced_teams(&[env.initial_rating(); 8], k, &env);
            assert_eq!(split.team_a_indices, (0..k).collect::<Vec<_>>());
        }
    }

    #[test]
    fn exact_cutoff() {
        assert!(small_search(20, 10));
        assert!(!small_search(21, 10));
        let env = TrueSkillEnv::default();
        let pool: Vec<_> = (1..=20).map(|i| rating(f64::from(i), 4.)).collect();
        let split = partition_balanced_teams(&pool, 10, &env);
        assert!(split.exact_optimum);
        assert_eq!(split.team_a_indices[0], 0);
        assert_eq!(split.mean_gap, 0.);
    }

    #[test]
    fn large_pool_local_optimum() {
        let env = TrueSkillEnv::default();
        let pool: Vec<_> = (1..=24)
            .map(|i| rating(f64::from(i * i % 53), 4.))
            .collect();
        let split = partition_balanced_teams(&pool, 12, &env);
        assert!(!split.exact_optimum);
        assert_eq!(split, partition_balanced_teams(&pool, 12, &env));
        assert_eq!(split.team_a_indices[0], 0);
        assert_eq!(split.team_a_indices.len(), 12);
        let mut all = split.team_a_indices.clone();
        all.extend(&split.team_b_indices);
        all.sort_unstable();
        assert_eq!(all, (0..24).collect::<Vec<_>>());
        let sum = |indices: &[usize]| indices.iter().map(|&i| pool[i].mu).sum::<f64>();
        let gap = sum(&split.team_a_indices) - sum(&split.team_b_indices);
        for &i in &split.team_a_indices {
            for &j in &split.team_b_indices {
                assert!((gap + 2. * (pool[j].mu - pool[i].mu)).abs() >= split.mean_gap);
            }
        }
        close(
            split.win_prob_a + split.draw_prob + split.win_prob_b,
            1.,
            1e-15,
        );
    }
}
