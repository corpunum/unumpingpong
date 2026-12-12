// SPDX-License-Identifier: Apache-2.0
//! Two-player Gaussian ratings, adaptive tournament design, and sequential inference.
//! Ratings use independent Gaussian priors, independent performance noise of standard
//! deviation `beta` per player, and a draw margin in the same units as skill.
//! Updates return moment-matched marginal ratings for use as the next priors.

use crate::stats_math::{normal_half_mass, normal_upper_tail, PHI_ZERO};
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchmakingError {
    InvalidRating,
    InvalidPerformanceModel,
    ImpossibleDraw,
    InvalidPair,
    InvalidProbability,
    NumericalLimit,
}

impl fmt::Display for MatchmakingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRating => {
                "skill needs a finite mean and positive finite standard deviation"
            }
            Self::InvalidPerformanceModel => {
                "expected positive finite beta and nonnegative finite draw margin"
            }
            Self::ImpossibleDraw => "a zero draw margin assigns zero probability to a draw",
            Self::InvalidPair => "match history needs distinct, in-range player indices",
            Self::InvalidProbability => {
                "score, null mean, or significance level outside its domain"
            }
            Self::NumericalLimit => "rating calculation exceeds floating-point range",
        })
    }
}

impl std::error::Error for MatchmakingError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkillRating {
    mu: f64,
    sigma: f64,
}

impl SkillRating {
    pub fn new(mu: f64, sigma: f64) -> Result<Self, MatchmakingError> {
        if !mu.is_finite() || !(sigma > 0.0 && sigma.is_finite()) {
            return Err(MatchmakingError::InvalidRating);
        }
        let rating = Self { mu, sigma };
        if !rating.conservative_estimate().is_finite() {
            return Err(MatchmakingError::NumericalLimit);
        }
        Ok(rating)
    }

    pub fn mu(self) -> f64 {
        self.mu
    }

    pub fn sigma(self) -> f64 {
        self.sigma
    }

    /// Three-standard-deviation lower skill estimate.
    pub fn conservative_estimate(self) -> f64 {
        (-3.0_f64).mul_add(self.sigma, self.mu)
    }
}

/// The result from the first player's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Draw,
    Loss,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutcomeProbabilities {
    pub win: f64,
    pub draw: f64,
    pub loss: f64,
}

fn density(z: f64) -> f64 {
    PHI_ZERO * (-0.5 * z * z).exp()
}

pub(crate) fn cdf(z: f64) -> f64 {
    if z <= -2.0 {
        normal_upper_tail(-z)
    } else if z >= 2.0 {
        1.0 - normal_upper_tail(z)
    } else {
        0.5 + normal_half_mass(z)
    }
}

// Positive nodes and weights of 16-point Gauss–Legendre quadrature on [-1,1].
const GAUSS: [(f64, f64); 8] = [
    (0.09501250983763744, 0.1894506104550685),
    (0.2816035507792589, 0.1826034150449236),
    (0.4580167776572274, 0.16915651939500254),
    (0.6178762444026438, 0.14959598881657673),
    (0.755404408355003, 0.12462897125553387),
    (0.8656312023878318, 0.09515851168249278),
    (0.9445750230732326, 0.06225352393864789),
    (0.9894009349916499, 0.027152459411754096),
];

fn integrate_nodes(lo: f64, hi: f64, mut visit: impl FnMut(f64, f64)) {
    let half = (hi - lo) * 0.5;
    let mid = lo + half;
    for (node, weight) in GAUSS {
        visit(mid - half * node, half * weight);
        visit(mid + half * node, half * weight);
    }
}

fn probabilities(t: f64, eps: f64) -> OutcomeProbabilities {
    partition(t - eps, -t - eps, eps)
}

// Accept the standardized distances to the two thresholds separately. This
// matters for information gain when the noise is tiny relative to skill.
fn partition(win_z: f64, loss_z: f64, eps: f64) -> OutcomeProbabilities {
    let near = win_z.max(loss_z);
    let far = -win_z.min(loss_z);
    let draw = if eps == 0.0 {
        0.0
    } else if eps * near.abs().max(1.0) < 0.125 {
        // Preserve the interval width even if its endpoints round together.
        let mut integral = 0.0;
        integrate_nodes(-1.0, 1.0, |u, w| {
            integral += w * density(eps.mul_add(u + 1.0, near))
        });
        eps * integral
    } else if near <= 0.0 {
        let half_mass = |z| {
            if z < 2.0 {
                normal_half_mass(z)
            } else {
                0.5 - normal_upper_tail(z)
            }
        };
        half_mass(-near) + half_mass(far)
    } else {
        cdf(-near) - cdf(-far)
    };
    OutcomeProbabilities {
        win: cdf(win_z),
        draw,
        loss: cdf(loss_z),
    }
}

#[derive(Clone, Copy)]
struct Performance {
    noise: f64,
    margin: f64,
}

impl Performance {
    fn new(beta: f64, margin: f64) -> Result<Self, MatchmakingError> {
        if !(beta > 0.0 && beta.is_finite() && margin >= 0.0 && margin.is_finite()) {
            return Err(MatchmakingError::InvalidPerformanceModel);
        }
        let noise = std::f64::consts::SQRT_2 * beta;
        if !noise.is_finite() {
            return Err(MatchmakingError::NumericalLimit);
        }
        Ok(Self { noise, margin })
    }

    fn pair(self, a: SkillRating, b: SkillRating) -> Result<PairModel, MatchmakingError> {
        let skill_sd = a.sigma.hypot(b.sigma);
        let c = self.noise.hypot(skill_sd);
        let t = (a.mu - b.mu) / c;
        let eps = self.margin / c;
        if !c.is_finite() || !t.is_finite() || !eps.is_finite() {
            return Err(MatchmakingError::NumericalLimit);
        }
        Ok(PairModel {
            t,
            eps,
            c,
            skill_sd,
            performance: self,
        })
    }
}

struct PairModel {
    t: f64,
    eps: f64,
    c: f64,
    skill_sd: f64,
    performance: Performance,
}

impl PairModel {
    fn quality(&self) -> f64 {
        self.performance.noise / self.c * (-0.5 * self.t * self.t).exp()
    }
}

/// Predictive probabilities for a performance difference above, within, or below the margin.
pub fn outcome_probabilities(
    a: SkillRating,
    b: SkillRating,
    beta: f64,
    draw_margin: f64,
) -> Result<OutcomeProbabilities, MatchmakingError> {
    let pair = Performance::new(beta, draw_margin)?.pair(a, b)?;
    Ok(probabilities(pair.t, pair.eps))
}

pub fn draw_probability(
    a: SkillRating,
    b: SkillRating,
    beta: f64,
    draw_margin: f64,
) -> Result<f64, MatchmakingError> {
    Ok(outcome_probabilities(a, b, beta, draw_margin)?.draw)
}

// Conditional standard normal mean (v), variance, and removed variance (w).
// Carry both variance and w so either quantity can be much smaller than one.
struct Moments {
    v: f64,
    variance: f64,
    w: f64,
}

fn above(lower: f64) -> Moments {
    if lower > 10.0 {
        // Inverse Mills ratio = x + 1/(x + 2/(x + ...)). Differentiate the
        // small excess directly: Var[Z | Z>x] = -d/dx (Mills(x) - x).
        let (mut excess, mut variance) = (0.0, 0.0);
        for k in (1..=16).rev() {
            let reciprocal = 1.0 / (lower + excess);
            excess = f64::from(k) * reciprocal;
            variance = excess * reciprocal * (1.0 - variance);
        }
        Moments {
            v: lower + excess,
            variance,
            w: 1.0 - variance,
        }
    } else {
        let v = density(lower) / cdf(-lower);
        let w = if v == 0.0 { 0.0 } else { v * (v - lower) };
        Moments {
            v,
            variance: 1.0 - w,
            w,
        }
    }
}

fn draw_moments(t: f64, eps: f64) -> Moments {
    let center = t.abs();
    let near = center - eps;
    if near <= 0.0 && eps >= 1.0 {
        // The interval contains the mode and has ample mass. Integration by
        // parts yields w directly, including for nearly uninformative draws.
        let far = center + eps;
        let mass = probabilities(t, eps).draw;
        let v = density(near) * (-(-2.0 * center * eps).exp_m1()) / mass;
        let far_term = if far.is_finite() {
            far * density(far)
        } else {
            0.0
        };
        let w = v * v + (far_term - near * density(near)) / mass;
        return Moments {
            v: -v.copysign(t),
            variance: 1.0 - w,
            w,
        };
    }

    // Shift to the nearest endpoint and factor out its (possibly underflowing)
    // density. Integrate in units of the local tail length. Beyond the cutoff
    // the relative density is at most exp(-50); retain the full narrow interval.
    let scale = near.max(1.0);
    let cutoff = if near >= 1.0 { 50.0 } else { 12.0 };
    let length = ((eps * scale) * 2.0).min(cutoff);
    let width = length / scale;
    let panels = (length / 3.0).ceil().max(1.0) as u32;
    let mut raw = [0.0; 3];
    for i in 0..panels {
        integrate_nodes(
            f64::from(i) / f64::from(panels),
            f64::from(i + 1) / f64::from(panels),
            |u, w| {
                let offset = width * u;
                let mass = w * ((-near * offset) - 0.5 * offset * offset).exp();
                raw[0] += mass;
                raw[1] += mass * u;
                raw[2] += mass * u * u;
            },
        );
    }
    let mean = raw[1] / raw[0];
    let variance = width * width * (raw[2] / raw[0] - mean * mean);
    let v = if t == 0.0 {
        0.0
    } else {
        -(width.mul_add(mean, near)).copysign(t)
    };
    Moments {
        v,
        variance,
        w: 1.0 - variance,
    }
}

/// Condition on the observed performance difference and project each skill
/// marginal onto a Gaussian. No dynamics variance is added. A variance reduction
/// smaller than half an ulp can round back to the prior standard deviation.
/// See [Herbrich, Minka & Graepel](https://www.herbrich.me/papers/trueskill.pdf).
pub fn update_head_to_head(
    a: SkillRating,
    b: SkillRating,
    outcome: Outcome,
    beta: f64,
    draw_margin: f64,
) -> Result<(SkillRating, SkillRating), MatchmakingError> {
    let pair = Performance::new(beta, draw_margin)?.pair(a, b)?;
    let mut moments = match outcome {
        Outcome::Win => above(pair.eps - pair.t),
        Outcome::Loss => above(pair.eps + pair.t),
        Outcome::Draw if draw_margin == 0.0 => return Err(MatchmakingError::ImpossibleDraw),
        Outcome::Draw => draw_moments(pair.t, pair.eps),
    };
    if outcome == Outcome::Loss {
        moments.v = -moments.v;
    }
    let update = |player: SkillRating, other: SkillRating, direction: f64| {
        let share = player.sigma / pair.c;
        let mu = (direction * share * moments.v).mul_add(player.sigma, player.mu);
        let sd_ratio = if share * share * moments.w < 0.5 {
            (-share * share).mul_add(moments.w, 1.0).sqrt()
        } else {
            // Orthogonal (unobserved) component plus the truncated component.
            let orthogonal = other.sigma.hypot(pair.performance.noise) / pair.c;
            orthogonal.hypot(share * moments.variance.sqrt())
        };
        SkillRating::new(mu, player.sigma * sd_ratio)
    };
    Ok((update(a, b, 1.0)?, update(b, a, -1.0)?))
}

impl OutcomeProbabilities {
    fn entropy(self) -> f64 {
        [self.win, self.draw, self.loss]
            .into_iter()
            .filter(|&p| p > 0.0)
            .map(|p| -p * p.ln())
            .sum()
    }
}

// One term of KL(p || q), including the cancelling linear term q-p. This
// form keeps tiny information gains positive when both laws are almost equal.
fn divergence_term(p: f64, q: f64) -> f64 {
    if q == 0.0 {
        return 0.0; // category with unrepresentably small predictive mass
    }
    if p == 0.0 {
        return q;
    }
    let delta = p - q;
    let r = delta / q;
    if r.abs() < 1e-4 {
        delta * r * (0.5 + r * (-1.0 / 6.0 + r * (1.0 / 12.0 - r / 20.0)))
    } else if r.abs() < 0.5 {
        p * r.ln_1p() - delta
    } else {
        p * (p.ln() - q.ln()) - delta
    }
}

impl PairModel {
    // I(skills; Y) = E_D[KL(P(Y | D) || P(Y))], since Y depends on the
    // two skills only through their Gaussian difference D.
    fn information(&self) -> f64 {
        let prior = probabilities(self.t, self.eps);
        let entropy = prior.entropy();
        let noise = self.performance.noise / self.c;
        let spread = self.skill_sd / self.c;
        if entropy == 0.0 || spread == 0.0 {
            return 0.0;
        }
        if noise == 0.0 {
            return entropy;
        }
        let win = self.t - self.eps;
        let loss = -self.t - self.eps;
        let eps = self.performance.margin / self.performance.noise;
        // Split at each threshold and its noise-scale shoulders, even if a
        // near-deterministic transition is much narrower than a normal panel.
        const LIMIT: f64 = 38.6;
        let mut cuts = vec![-LIMIT, LIMIT];
        for threshold in [-win, loss] {
            for k in [-8.0, 0.0, 8.0] {
                let z = (threshold + k * noise) / spread;
                if (-LIMIT..LIMIT).contains(&z) {
                    cuts.push(z);
                }
            }
        }
        cuts.sort_by(f64::total_cmp);
        let mut information = 0.0;
        for window in cuts.windows(2) {
            let width = window[1] - window[0];
            let panels = (width / 1.5).ceil() as u32;
            for i in 0..panels {
                let edge = |j| window[0] + width * (f64::from(j) / f64::from(panels));
                integrate_nodes(edge(i), edge(i + 1), |z, w| {
                    let p = partition(
                        spread.mul_add(z, win) / noise,
                        (-spread).mul_add(z, loss) / noise,
                        eps,
                    );
                    let kl = divergence_term(p.win, prior.win)
                        + divergence_term(p.draw, prior.draw)
                        + divergence_term(p.loss, prior.loss);
                    information += (w * density(z)) * kl;
                });
            }
        }
        information.clamp(0.0, entropy)
    }
}

/// Expected reduction in Shannon entropy of the joint skills, in nats. The
/// one-dimensional expectation over the skill difference uses Gaussian quadrature.
pub fn information_gain(
    a: SkillRating,
    b: SkillRating,
    beta: f64,
    draw_margin: f64,
) -> Result<f64, MatchmakingError> {
    Ok(Performance::new(beta, draw_margin)?
        .pair(a, b)?
        .information())
}

/// TrueSkill draw quality, sqrt(2 beta² / c²) exp(−(mu_a−mu_b)² / (2 c²)).
pub fn draw_quality(a: SkillRating, b: SkillRating, beta: f64) -> Result<f64, MatchmakingError> {
    Ok(Performance::new(beta, 0.0)?.pair(a, b)?.quality())
}

type Pair = (usize, usize);

fn history(n: usize, played: &[Pair]) -> Result<HashSet<Pair>, MatchmakingError> {
    played
        .iter()
        .map(|&(i, j)| {
            if i == j || i >= n || j >= n {
                Err(MatchmakingError::InvalidPair)
            } else {
                Ok((i.min(j), i.max(j)))
            }
        })
        .collect()
}

/// Highest mutual information among eligible pairs; ties prefer higher draw
/// quality, then lower player indices. A fully played field yields `None`.
pub fn select_next_match(
    players: &[SkillRating],
    played: &[Pair],
    beta: f64,
    draw_margin: f64,
) -> Result<Option<Pair>, MatchmakingError> {
    let model = Performance::new(beta, draw_margin)?;
    let played = history(players.len(), played)?;
    let mut best = None;
    let mut best_score = (-1.0, -1.0);
    for (i, &a) in players.iter().enumerate() {
        for (j, &b) in players.iter().enumerate().skip(i + 1) {
            if !played.contains(&(i, j)) {
                let pair = model.pair(a, b)?;
                let score = (pair.information(), pair.quality());
                if score > best_score {
                    best = Some((i, j));
                    best_score = score;
                }
            }
        }
    }
    Ok(best)
}

#[derive(Clone, Copy, Default)]
struct Matching {
    count: usize,
    weight: f64,
    partner: Option<usize>,
}

// Memoize the best round on each remaining vertex set. The first player can
// face any eligible opponent or take a bye; these cases exhaust all matchings.
fn best_round(
    field: &[usize],
    edges: &[Vec<Option<f64>>],
    max_edge: f64,
    memo: &mut HashMap<Vec<usize>, Matching>,
    tie_ids: Option<&[usize]>,
) -> Matching {
    if field.len() < 2 {
        return Matching::default();
    }
    if let Some(&known) = memo.get(field) {
        return known;
    }
    let first = field[0];
    let mut opponents: Vec<_> = field[1..]
        .iter()
        .filter_map(|&j| edges[first][j].map(|w| (Some(j), w)))
        .collect();
    // Stable sort preserves roster order at equal weights. Explore byes last.
    opponents.sort_by(|a, b| {
        b.1.total_cmp(&a.1).then_with(|| {
            let key = |p: Option<usize>| tie_ids.zip(p).map(|(ids, i)| ids[i]);
            key(a.0).cmp(&key(b.0))
        })
    });
    opponents.push((None, 0.0));
    // Repeated addition bounds even the rounded weight sum, and certifies
    // optimality immediately for full rounds of equally rated players.
    let full_count = field.len() / 2;
    let max_weight = (0..full_count).fold(0.0, |sum, _| sum + max_edge);
    let mut best = Matching::default();
    for (partner, weight) in opponents {
        let remaining: Vec<_> = field[1..]
            .iter()
            .copied()
            .filter(|&j| Some(j) != partner)
            .collect();
        let matched = usize::from(partner.is_some());
        if matched + remaining.len() / 2 < best.count {
            continue;
        }
        // Half the sum of each available vertex's best incident weight bounds
        // any completion. Allow for rounding in the two different sum orders.
        if best.count > 0 && matched + remaining.len() / 2 == best.count {
            let upper = weight
                + 0.5
                    * remaining
                        .iter()
                        .map(|&i| {
                            remaining
                                .iter()
                                .filter_map(|&j| edges[i][j])
                                .fold(0.0, f64::max)
                        })
                        .sum::<f64>();
            if upper * (1.0 + 4.0 * f64::EPSILON * field.len() as f64) < best.weight {
                continue;
            }
        }
        let tail = best_round(&remaining, edges, max_edge, memo, tie_ids);
        let score = (tail.count + matched, tail.weight + weight);
        let prefer_id = tie_ids.is_some_and(|ids| {
            let key = |p: Option<usize>| p.map_or(usize::MAX, |i| ids[i]);
            key(partner) < key(best.partner)
        });
        if score > (best.count, best.weight) || (score == (best.count, best.weight) && prefer_id) {
            best = Matching {
                count: score.0,
                weight: score.1,
                partner,
            };
            if score == (full_count, max_weight) {
                break;
            }
        }
    }
    memo.insert(field.to_vec(), best);
    best
}

/// Maximum-cardinality round without rematches. Among such rounds, maximize
/// total draw quality. Unpaired indices have byes. Exact subset optimization
/// takes exponential time and space in the worst case; intended for small fields.
pub fn swiss_round_pairings(
    players: &[SkillRating],
    played: &[Pair],
    beta: f64,
) -> Result<Vec<Pair>, MatchmakingError> {
    let model = Performance::new(beta, 0.0)?;
    let n = players.len();
    let played = history(n, played)?;
    let mut edges = vec![vec![None; n]; n];
    for i in 0..n {
        for j in i + 1..n {
            if !played.contains(&(i, j)) {
                let quality = model.pair(players[i], players[j])?.quality();
                edges[i][j] = Some(quality);
                edges[j][i] = Some(quality);
            }
        }
    }
    Ok(maximum_matching(&edges, None))
}

/// Maximize cardinality first, then total nonnegative edge weight.
pub(crate) fn maximum_matching(edges: &[Vec<Option<f64>>], tie_ids: Option<&[usize]>) -> Vec<Pair> {
    let mut memo = HashMap::new();
    let mut field: Vec<_> = (0..edges.len()).collect();
    let max_edge = edges
        .iter()
        .flatten()
        .flatten()
        .copied()
        .fold(0.0, f64::max);
    best_round(&field, edges, max_edge, &mut memo, tie_ids);
    let mut round = Vec::new();
    while field.len() >= 2 {
        let partner = memo[&field].partner;
        let first = field[0];
        if let Some(j) = partner {
            round.push((first, j));
        }
        field.retain(|&j| j != first && Some(j) != partner);
    }
    round
}

#[derive(Clone, Copy, Default, Debug)]
struct Capital {
    plus: f64,
    minus: f64,
}

impl Capital {
    fn bet(&mut self, stake: f64, residual: f64) {
        let change = stake * residual;
        self.plus += change.ln_1p();
        self.minus += (-change).ln_1p();
    }

    fn log_mixture(self) -> f64 {
        // log((exp(plus) + exp(minus))/2). Near equal capitals use
        // cosh(x)-1 = 2 sinh(x/2)^2 to retain deviations near one.
        let gap = (self.plus - self.minus).abs();
        if gap < 1.0 {
            0.5 * (self.plus + self.minus) + (2.0 * (0.25 * gap).sinh().powi(2)).ln_1p()
        } else {
            self.plus.max(self.minus) + (-gap).exp().ln_1p() - std::f64::consts::LN_2
        }
    }
}

/// Equal-wealth mixture of the positive and negative betting capitals of
/// [Waudby-Smith & Ramdas (2024), §4](https://doi.org/10.1093/jrsssb/qkad009).
/// For each candidate m and bounded score X, each factor 1 ± λ(X−m) is positive
/// and has conditional expectation one if E[X_t | past] = m. The stake uses only
/// past scores. Both products and their initial 50:50 mixture are therefore
/// nonnegative martingales starting at one. Ville bounds the probability of ever
/// crossing 1/alpha at the true mean by alpha, including under optional stopping.
///
/// Updating the designated null takes O(1) time per score. O(t) stored scores
/// and predictable stakes allow exact numerical inversion at any observation time.
#[derive(Clone, Debug)]
pub struct BettingConfidenceSequence {
    log_threshold: f64,
    null_mean: f64,
    capital: Capital,
    bets: Vec<(f64, f64)>,
    regularized_sum: f64,
    regularized_squares: f64,
}

impl BettingConfidenceSequence {
    pub fn new(null_mean: f64, alpha: f64) -> Result<Self, MatchmakingError> {
        if !(0.0..=1.0).contains(&null_mean) || !(0.0 < alpha && alpha < 1.0) {
            return Err(MatchmakingError::InvalidProbability);
        }
        Ok(Self {
            log_threshold: -alpha.ln(),
            null_mean,
            capital: Capital::default(),
            bets: Vec::new(),
            regularized_sum: 0.5,
            regularized_squares: 0.25,
        })
    }

    pub fn push(&mut self, score: f64) -> Result<(), MatchmakingError> {
        if !(0.0..=1.0).contains(&score) {
            return Err(MatchmakingError::InvalidProbability);
        }
        let t = self.bets.len() as f64 + 1.0;
        // Predictable variance plug-in (eq. 15), with a uniform 3/4 cap so
        // the SAME stake is admissible at every candidate, including 0 and 1.
        // The estimate of variance before score t is regularized_squares/t.
        let stake = (2.0 * (self.log_threshold + std::f64::consts::LN_2)
            / (self.regularized_squares * t.ln_1p()))
        .sqrt()
        .min(0.75);
        self.capital.bet(stake, score - self.null_mean);
        self.bets.push((score, stake));
        self.regularized_sum += score;
        let residual = score - self.regularized_sum / (t + 1.0);
        self.regularized_squares += residual * residual;
        Ok(())
    }

    /// Current log e-value for the designated null, including above f64's
    /// exponentiation range. Compare with −ln(alpha) for threshold decisions.
    pub fn log_e_value(&self) -> f64 {
        if self.bets.len() <= 1 {
            0.0
        } else {
            self.capital.log_mixture()
        }
    }

    /// Current e-value, conservatively capped at f64::MAX on overflow.
    pub fn e_value(&self) -> f64 {
        self.log_e_value().exp().min(f64::MAX)
    }

    fn log_at(&self, m: f64) -> f64 {
        let mut capital = Capital::default();
        for &(score, stake) in &self.bets {
            capital.bet(stake, score - m);
        }
        capital.log_mixture()
    }

    /// Closure of {m in [0,1] : E_t(m) < 1/alpha}, with roots rounded outward.
    /// This is the time-t confidence sequence interval, before running intersection.
    pub fn interval(&self) -> (f64, f64) {
        if self.bets.len() <= 1 {
            return (0.0, 1.0);
        }
        // Each product of positive affine factors with same-sign slopes is
        // convex in m (all terms of its second derivative are nonnegative).
        // At the stake-weighted mean both products are <=1 by AM-GM.
        let (mut weighted, mut total) = (0.0, 0.0);
        for &(score, stake) in &self.bets {
            weighted += stake * score;
            total += stake;
        }
        let center = (weighted / total).clamp(0.0, 1.0);
        let boundary = |endpoint: f64| {
            if self.log_at(endpoint) < self.log_threshold {
                return endpoint;
            }
            // Nonnegative IEEE floats have the same ordering as their bit
            // patterns. Bisect to adjacent representable values, even near 0.
            let mut inside = center.to_bits();
            let mut outside = endpoint.to_bits();
            while inside.abs_diff(outside) > 1 {
                let mid = inside.min(outside) + inside.abs_diff(outside) / 2;
                if self.log_at(f64::from_bits(mid)) < self.log_threshold {
                    inside = mid;
                } else {
                    outside = mid;
                }
            }
            f64::from_bits(outside)
        };
        (boundary(0.0), boundary(1.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EProcessResult {
    pub lower: f64,
    pub upper: f64,
    pub e_value: f64,
    pub log_e_value: f64,
}

/// Batch equivalent of pushing each score, then querying the interval and e-value.
pub fn evaluate_e_process(
    scores: &[f64],
    null_mean: f64,
    alpha: f64,
) -> Result<EProcessResult, MatchmakingError> {
    let mut process = BettingConfidenceSequence::new(null_mean, alpha)?;
    for &score in scores {
        process.push(score)?;
    }
    let (lower, upper) = process.interval();
    Ok(EProcessResult {
        lower,
        upper,
        e_value: process.e_value(),
        log_e_value: process.log_e_value(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_mills_moments_across_the_tail_branch() {
        // 160-digit erfc and density reference calculations.
        for (lower, v, variance) in [
            (10.0, 10.098093233962512, 0.009445377825656262),
            (10.1, 10.197157545956836, 0.00926919709959253),
            (30.0, 30.033259667433676, 0.001103771511890091),
        ] {
            let moments = above(lower);
            assert!((moments.v - v).abs() < 1e-14);
            assert!((moments.variance - variance).abs() < 3e-14);
            assert!((moments.w - (1.0 - variance)).abs() < 3e-14);
        }
        let extreme = above(1e100);
        assert_eq!(extreme.v, 1e100);
        assert!((extreme.variance / 1e-200 - 1.0).abs() < 1e-15);
    }

    #[test]
    fn double_truncation_retains_tail_and_narrow_interval_variance() {
        for (t, eps, v, variance) in [
            (30.1, 0.1, -30.032776307243488, 0.001007006863403232),
            (30.5, 0.5, -30.033259667433622, 0.0011037715118352822),
            (1.0, 0.5, -0.9206446052220353, 0.07694209794244919),
            (0.5, 1.0, -0.35627288417705977, 0.2802481501512251),
            (0.0, 2.0, 0.0, 0.7737413035499232),
        ] {
            let moments = draw_moments(t, eps);
            assert!((moments.v - v).abs() < 8e-15);
            assert!((moments.variance - variance).abs() < 2e-15);
        }
        let narrow = draw_moments(30.0, 1e-12);
        assert!((narrow.variance / (1e-24 / 3.0) - 1.0).abs() < 2e-14);
    }
}
