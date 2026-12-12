// SPDX-License-Identifier: Apache-2.0
//! Contextual matchmaking, prompt evolution and information-optimal benchmark design.
//!
//! Arms and matrix indices are zero-based. Matrices are row-major. Higher
//! rewards and benchmark scores are better. Log determinants use natural logs.
//!
//! Use a common arm to learn the value of features across matchings, or
//! give each arm a separate regression. Record the decision against the
//! oracle before updating on the observed reward.
//!
//! ```
//! use upp_core::bandit_curriculum_arena::*;
//!
//! let choices = [
//!     ContextualMatchCandidate::from_features(0, 0, 1, &[1.], 0.1, 0.5, 0.3)?,
//!     ContextualMatchCandidate::from_features(0, 0, 2, &[1.], 0.4, 0.2, 0.2)?,
//! ];
//! let mut policy = LinUcbMatchmaker::new(LinUcbConfig {
//!     arms: 1, dimension: 4, ..Default::default()
//! })?;
//! let mut oracle = ArenaBanditEvaluator::new(vec![vec![1., -1., 1., -1.]], vec![])?;
//! let decision = policy.select(&choices)?;
//! let reward = oracle.record(&choices, &decision)?;
//! policy.update(&choices[decision.candidate_index], reward)?;
//! # Ok::<(), Error>(())
//! ```
//!
//! [`EvolutionaryCurriculumScheduler`] adapts a prompt population to a
//! changing model pool. For offline evaluation, [`select_coreset`] designs
//! a fixed-size benchmark and [`find_minimal_coreset`] certifies the smallest
//! size attaining a ranking threshold on the calibration models.

use serde::{Deserialize, Serialize};
use std::fmt;

pub type Matrix = Vec<Vec<f64>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidSize,
    InvalidConfig,
    InvalidValue,
    InvalidCovariance,
    InvalidMatch,
    NumericalLimit,
    NoConvergence,
    Unattainable,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSize => "empty input, invalid index or mismatched dimensions",
            Self::InvalidConfig => "invalid arena or solver parameter",
            Self::InvalidValue => "nonfinite or out-of-range data",
            Self::InvalidCovariance => "expected a symmetric positive definite matrix",
            Self::InvalidMatch => "expected distinct models and a valid arm",
            Self::NumericalLimit => "calculation exceeded floating-point precision or range",
            Self::NoConvergence => "solver failed to reach the required accuracy",
            Self::Unattainable => "rank threshold unreachable within the prompt budget",
        })
    }
}
impl std::error::Error for Error {}

fn positive(x: f64) -> bool {
    x.is_finite() && x > 0.
}

fn finite(x: f64) -> Result<f64, Error> {
    x.is_finite().then_some(x).ok_or(Error::NumericalLimit)
}

fn check_vector(x: &[f64], n: usize) -> Result<(), Error> {
    if n == 0 || x.len() != n {
        return Err(Error::InvalidSize);
    }
    if x.iter().any(|v| !v.is_finite()) {
        return Err(Error::InvalidValue);
    }
    Ok(())
}

fn sigmoid(z: f64) -> f64 {
    let tail = (-z.abs()).exp();
    if z < 0. {
        tail / (1. + tail)
    } else {
        1. / (1. + tail)
    }
}

fn dot(x: &[f64], y: &[f64]) -> f64 {
    debug_assert_eq!(x.len(), y.len());
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}

fn mat_vec(a: &[Vec<f64>], x: &[f64]) -> Vec<f64> {
    a.iter().map(|row| dot(row, x)).collect()
}

fn diagonal(n: usize, value: f64) -> Matrix {
    let mut a = vec![vec![0.; n]; n];
    for (i, row) in a.iter_mut().enumerate() {
        row[i] = value;
    }
    a
}

fn add_outer(a: &mut [Vec<f64>], x: &[f64], y: &[f64]) {
    for (row, u) in a.iter_mut().zip(x) {
        for (v, w) in row.iter_mut().zip(y) {
            *v += u * w;
        }
    }
}

fn check_symmetric(a: &[Vec<f64>]) -> Result<(), Error> {
    if a.is_empty() {
        return Err(Error::InvalidSize);
    }
    for (i, row) in a.iter().enumerate() {
        check_vector(row, a.len())?;
        if row[i] <= 0. {
            return Err(Error::InvalidCovariance);
        }
        for (j, &v) in row[..i].iter().enumerate() {
            let w = a[j][i];
            if (v - w).abs() > 64. * f64::EPSILON * v.abs().max(w.abs()) {
                return Err(Error::InvalidCovariance);
            }
        }
    }
    Ok(())
}

/// Factor a symmetric positive definite matrix as L Lᵀ without adding jitter.
pub fn cholesky_lower(a: &[Vec<f64>]) -> Result<Matrix, Error> {
    check_symmetric(a)?;
    let mut l = diagonal(a.len(), 0.);
    for (i, row) in a.iter().enumerate() {
        for (j, &v) in row[..=i].iter().enumerate() {
            let r = finite(v - dot(&l[i][..j], &l[j][..j]))?;
            l[i][j] = if i != j {
                finite(r / l[j][j])?
            } else if r > 0. {
                r.sqrt()
            } else {
                return Err(Error::InvalidCovariance);
            };
        }
    }
    Ok(l)
}

fn solve_factor(l: &[Vec<f64>], mut x: Vec<f64>) -> Result<Vec<f64>, Error> {
    for (i, row) in l.iter().enumerate() {
        x[i] = finite((x[i] - dot(&row[..i], &x[..i])) / row[i])?;
    }
    for i in (0..l.len()).rev() {
        let residual = l[i + 1..]
            .iter()
            .zip(&x[i + 1..])
            .fold(x[i], |r, (row, v)| r - row[i] * v);
        x[i] = finite(residual / l[i][i])?;
    }
    Ok(x)
}

fn solve_spd(a: &[Vec<f64>], b: &[f64]) -> Result<Vec<f64>, Error> {
    check_vector(b, a.len())?;
    solve_factor(&cholesky_lower(a)?, b.to_vec())
}

fn invert_factor(l: &[Vec<f64>]) -> Result<Matrix, Error> {
    let mut inverse = diagonal(l.len(), 0.);
    for i in 0..l.len() {
        let mut basis = vec![0.; l.len()];
        basis[i] = 1.;
        let col = solve_factor(l, basis)?;
        for (j, &x) in col[i..].iter().enumerate() {
            inverse[i + j][i] = x;
            inverse[i][i + j] = x;
        }
    }
    Ok(inverse)
}

/// Invert an SPD matrix by triangular solves against the identity.
pub fn invert_spd(a: &[Vec<f64>]) -> Result<Matrix, Error> {
    invert_factor(&cholesky_lower(a)?)
}

/// Replace M⁻¹ with (M + x xᵀ)⁻¹ in O(d²). The caller must supply an
/// SPD inverse. A full Cholesky check belongs at periodic refactorization.
pub fn sherman_morrison_update(inverse: &mut [Vec<f64>], x: &[f64]) -> Result<(), Error> {
    check_vector(x, inverse.len())?;
    check_symmetric(inverse)?;
    let u = mat_vec(inverse, x);
    let q = finite(dot(x, &u))?;
    if q < 0. {
        return Err(Error::InvalidCovariance);
    }
    inverse_rank_one(inverse, &u, 1. + q)
}

// Reject a loss of diagonal precision before mutating, and mirror each
// off-diagonal entry.
fn inverse_rank_one(inverse: &mut [Vec<f64>], u: &[f64], denom: f64) -> Result<(), Error> {
    for (i, &v) in u.iter().enumerate() {
        if !positive(inverse[i][i] - (v / denom) * v) {
            return Err(Error::NumericalLimit);
        }
    }
    for (i, &v) in u.iter().enumerate() {
        let scale = v / denom;
        for (j, &w) in u[..=i].iter().enumerate() {
            inverse[i][j] -= scale * w;
            inverse[j][i] = inverse[i][j];
        }
    }
    Ok(())
}

// SplitMix64 expands even a zero seed into a nonzero xoshiro256** state.
#[derive(Clone, Debug)]
struct Rng {
    state: [u64; 4],
    spare: Option<f64>,
}

impl Rng {
    fn new(mut seed: u64) -> Self {
        let state = std::array::from_fn(|_| {
            seed = seed.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^ (z >> 31)
        });
        Self { state, spare: None }
    }

    fn next(&mut self) -> u64 {
        let s = &mut self.state;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }

    fn uniform(&mut self) -> f64 {
        // Midpoints of 2^52 bins avoid both endpoints for Box–Muller.
        ((self.next() >> 12) as f64 + 0.5) / (1_u64 << 52) as f64
    }

    fn index(&mut self, n: usize) -> usize {
        let n = n as u64;
        let threshold = n.wrapping_neg() % n;
        loop {
            let v = self.next();
            if v >= threshold {
                return (v % n) as usize;
            }
        }
    }

    fn normal(&mut self) -> f64 {
        if let Some(v) = self.spare.take() {
            return v;
        }
        let r = (-2. * self.uniform().ln()).sqrt();
        let (s, c) = (std::f64::consts::TAU * self.uniform()).sin_cos();
        self.spare = Some(r * s);
        r * c
    }
}

/// A single matching. Multiple candidates may use one arm to share its
/// coefficients. In hybrid LinUCB, `shared_context` is the additional vector z.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextualMatchCandidate {
    pub arm: usize,
    pub model_a: usize,
    pub model_b: usize,
    pub prompt_context: Vec<f64>,
    pub shared_context: Vec<f64>,
}

impl ContextualMatchCandidate {
    /// Append the absolute rating gap, combined uncertainty and cost to
    /// the supplied domain features. Use consistent units across rounds.
    pub fn from_features(
        arm: usize,
        model_a: usize,
        model_b: usize,
        domain: &[f64],
        rating_gap: f64,
        uncertainty: f64,
        cost: f64,
    ) -> Result<Self, Error> {
        if model_a == model_b {
            return Err(Error::InvalidMatch);
        }
        check_vector(domain, domain.len())?;
        if !rating_gap.is_finite()
            || [uncertainty, cost]
                .iter()
                .any(|&v| !v.is_finite() || v < 0.)
        {
            return Err(Error::InvalidValue);
        }
        let mut prompt_context = domain.to_vec();
        prompt_context.extend([rating_gap.abs(), uncertainty, cost]);
        Ok(Self {
            arm,
            model_a,
            model_b,
            prompt_context,
            shared_context: Vec::new(),
        })
    }

    fn validate(&self, dimension: usize, shared: usize) -> Result<(), Error> {
        if self.model_a == self.model_b {
            return Err(Error::InvalidMatch);
        }
        check_vector(&self.prompt_context, dimension)?;
        if shared != 0 || !self.shared_context.is_empty() {
            check_vector(&self.shared_context, shared)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchmakerDecision {
    /// Index in the supplied candidate slice. Exact ties favor earlier indices.
    pub candidate_index: usize,
    pub arm: usize,
    pub expected_reward: f64,
    /// UCB exploration bonus or Thompson sampling standard deviation.
    pub confidence_width: f64,
    /// Upper confidence bound or sampled reward, respectively.
    pub score: f64,
}

fn best_match(
    candidates: &[ContextualMatchCandidate],
    mut score: impl FnMut(&ContextualMatchCandidate) -> Result<MatchmakerDecision, Error>,
) -> Result<MatchmakerDecision, Error> {
    let (first, rest) = candidates.split_first().ok_or(Error::InvalidSize)?;
    let mut best = score(first)?;
    for (i, candidate) in rest.iter().enumerate() {
        let next = score(candidate)?;
        if next.score > best.score {
            best = MatchmakerDecision {
                candidate_index: i + 1,
                ..next
            };
        }
    }
    Ok(best)
}

// A = lambda I + sum x x', b = sum r x. Cache the mean so prediction
// doesn't need a second matrix-vector product. Rebuild the inverse every
// 64 observations to limit accumulated roundoff in rank-one updates.
#[derive(Clone, Debug)]
struct Ridge {
    design: Matrix,
    inverse: Matrix,
    b: Vec<f64>,
    mean: Vec<f64>,
    observations: u64,
}

fn check_bandit_size(arms: usize, local: usize, shared: usize) -> Result<(), Error> {
    let d = local.saturating_add(shared);
    if arms == 0
        || local == 0
        || d.saturating_mul(d).saturating_mul(arms) > isize::MAX as usize / size_of::<Ridge>()
    {
        return Err(Error::InvalidSize);
    }
    Ok(())
}

impl Ridge {
    fn new(d: usize, lambda: f64) -> Result<Self, Error> {
        if !positive(lambda) || !positive(lambda.recip()) {
            return Err(Error::InvalidConfig);
        }
        Ok(Self {
            design: diagonal(d, lambda),
            inverse: diagonal(d, lambda.recip()),
            b: vec![0.; d],
            mean: vec![0.; d],
            observations: 0,
        })
    }

    fn updated(&self, x: &[f64], reward: f64) -> Result<Self, Error> {
        let mut next = self.clone();
        next.observations = next
            .observations
            .checked_add(1)
            .ok_or(Error::NumericalLimit)?;
        add_outer(&mut next.design, x, x);
        if next.design.iter().flatten().any(|v| !v.is_finite()) {
            return Err(Error::NumericalLimit);
        }
        // A very informative observation can cancel most or all of a
        // diagonal entry even when the new precision is well conditioned.
        if next.observations % 64 == 0
            || sherman_morrison_update(&mut next.inverse, x).is_err()
            || next
                .inverse
                .iter()
                .enumerate()
                .any(|(i, row)| row[i] < f64::EPSILON.sqrt() * self.inverse[i][i])
        {
            next.inverse = invert_spd(&next.design)?;
        }
        for (bi, xi) in next.b.iter_mut().zip(x) {
            *bi = finite(reward.mul_add(*xi, *bi))?;
        }
        next.mean = mat_vec(&next.inverse, &next.b);
        if next.mean.iter().any(|v| !v.is_finite()) {
            return Err(Error::NumericalLimit);
        }
        Ok(next)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinUcbConfig {
    pub arms: usize,
    pub dimension: usize,
    /// Zero for disjoint LinUCB. A positive dimension enables the shared block.
    pub shared_dimension: usize,
    pub lambda: f64,
    pub alpha: f64,
}

impl Default for LinUcbConfig {
    fn default() -> Self {
        Self {
            arms: 2,
            dimension: 1,
            shared_dimension: 0,
            lambda: 1.,
            alpha: 1.,
        }
    }
}

#[derive(Clone, Debug)]
struct LinArm {
    local: Ridge,
    cross: Matrix,
}

impl LinArm {
    // Residual r = z - B' A^-1 x, where B = sum x z'.
    fn residual(&self, candidate: &ContextualMatchCandidate) -> Result<(Vec<f64>, f64), Error> {
        let x = &candidate.prompt_context;
        let u = mat_vec(&self.local.inverse, x);
        let mut r = candidate.shared_context.clone();
        for (row, ui) in self.cross.iter().zip(&u) {
            for (rj, bij) in r.iter_mut().zip(row) {
                *rj = finite((-ui).mul_add(*bij, *rj))?;
            }
        }
        Ok((r, finite(dot(x, &u))?.max(0.)))
    }
}

/// Ridge LinUCB with arm-specific coefficients and an optional shared block.
/// The shared system stores the Schur complement after eliminating all local
/// coefficients. Adding an observation only changes one arm and this system.
/// Use [`ArenaBanditEvaluator`] for cumulative regret against a known oracle.
#[derive(Clone, Debug)]
pub struct LinUcbMatchmaker {
    arms: Vec<LinArm>,
    shared: Ridge,
    alpha: f64,
}

impl LinUcbMatchmaker {
    pub fn new(config: LinUcbConfig) -> Result<Self, Error> {
        let LinUcbConfig {
            arms,
            dimension,
            shared_dimension,
            lambda,
            alpha,
        } = config;
        check_bandit_size(arms, dimension, shared_dimension)?;
        if !alpha.is_finite() || alpha < 0. {
            return Err(Error::InvalidConfig);
        }
        let arm = LinArm {
            local: Ridge::new(dimension, lambda)?,
            cross: vec![vec![0.; shared_dimension]; dimension],
        };
        Ok(Self {
            arms: vec![arm; arms],
            shared: Ridge::new(shared_dimension, lambda)?,
            alpha,
        })
    }

    pub fn beta_hat(&self) -> &[f64] {
        &self.shared.mean
    }

    /// The local estimate A^-1 (b - B beta).
    pub fn theta_hat(&self, arm: usize) -> Result<Vec<f64>, Error> {
        let a = self.arms.get(arm).ok_or(Error::InvalidMatch)?;
        let adjustment = mat_vec(&a.cross, self.beta_hat());
        let rhs: Vec<_> = a
            .local
            .b
            .iter()
            .zip(adjustment)
            .map(|(b, adj)| b - adj)
            .collect();
        mat_vec(&a.local.inverse, &rhs)
            .into_iter()
            .map(finite)
            .collect()
    }

    fn arm(&self, c: &ContextualMatchCandidate) -> Result<&LinArm, Error> {
        let a = self.arms.get(c.arm).ok_or(Error::InvalidMatch)?;
        c.validate(a.local.b.len(), self.shared.b.len())?;
        Ok(a)
    }

    /// Prediction plus alpha times the square root of the joint quadratic
    /// form x' A^-1 x + r' S^-1 r, where S is the Schur complement.
    pub fn score(&self, c: &ContextualMatchCandidate) -> Result<MatchmakerDecision, Error> {
        let arm = self.arm(c)?;
        let (r, local_variance) = arm.residual(c)?;
        let expected_reward =
            finite(dot(&c.prompt_context, &arm.local.mean) + dot(&r, self.beta_hat()))?;
        let variance = finite(local_variance + dot(&r, &mat_vec(&self.shared.inverse, &r)))?;
        let confidence_width = finite(self.alpha * variance.max(0.).sqrt())?;
        Ok(MatchmakerDecision {
            candidate_index: 0,
            arm: c.arm,
            expected_reward,
            confidence_width,
            score: finite(expected_reward + confidence_width)?,
        })
    }

    pub fn select(
        &self,
        candidates: &[ContextualMatchCandidate],
    ) -> Result<MatchmakerDecision, Error> {
        best_match(candidates, |c| self.score(c))
    }

    pub fn update(&mut self, c: &ContextualMatchCandidate, reward: f64) -> Result<(), Error> {
        let arm = self.arm(c)?;
        if !reward.is_finite() {
            return Err(Error::InvalidValue);
        }
        let x = &c.prompt_context;
        let local = arm.local.updated(x, reward)?;
        if !c.shared_context.is_empty() {
            // Applying Sherman–Morrison to the old local inverse gives
            // ΔS = rr' / (1 + x' A^-1 x) and the analogous RHS increment.
            let (mut r, variance) = arm.residual(c)?;
            let scale = (1. + variance).sqrt();
            for entry in &mut r {
                *entry /= scale;
            }
            let innovation = finite((reward - dot(x, &arm.local.mean)) / scale)?;
            let shared = self.shared.updated(&r, innovation)?;
            let mut cross = arm.cross.clone();
            add_outer(&mut cross, x, &c.shared_context);
            if cross.iter().flatten().any(|v| !v.is_finite()) {
                return Err(Error::NumericalLimit);
            }
            self.shared = shared;
            self.arms[c.arm].cross = cross;
        }
        self.arms[c.arm].local = local;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinearThompsonConfig {
    pub arms: usize,
    pub dimension: usize,
    /// Prior precision, so the prior covariance is lambda^-1 I.
    pub lambda: f64,
    /// Gaussian observation noise standard deviation.
    pub sigma: f64,
    /// Sampling standard deviation multiplier. One gives exact posterior
    /// sampling. Other values draw from the tempered law N(mean, v² A^-1).
    pub v: f64,
    pub seed: u64,
}

impl Default for LinearThompsonConfig {
    fn default() -> Self {
        Self {
            arms: 2,
            dimension: 1,
            lambda: 1.,
            sigma: 1.,
            v: 1.,
            seed: 0,
        }
    }
}

/// Independent Bayesian linear regressions. Dividing both x and reward
/// by sigma gives posterior precision A = lambda I + sum x x' / sigma².
/// Put all candidate features on one arm to learn a common parameter.
#[derive(Clone, Debug)]
pub struct LinearThompsonMatchmaker {
    arms: Vec<Ridge>,
    sigma: f64,
    v: f64,
    rng: Rng,
}

impl LinearThompsonMatchmaker {
    pub fn new(config: LinearThompsonConfig) -> Result<Self, Error> {
        let LinearThompsonConfig {
            arms,
            dimension,
            lambda,
            sigma,
            v,
            seed,
        } = config;
        check_bandit_size(arms, dimension, 0)?;
        if !positive(sigma) || !positive(sigma.powi(2)) || !positive(v) || !positive(v.powi(2)) {
            return Err(Error::InvalidConfig);
        }
        Ok(Self {
            arms: vec![Ridge::new(dimension, lambda)?; arms],
            sigma,
            v,
            rng: Rng::new(seed),
        })
    }

    fn arm(&self, index: usize) -> Result<&Ridge, Error> {
        self.arms.get(index).ok_or(Error::InvalidMatch)
    }

    pub fn posterior_mean(&self, arm: usize) -> Result<&[f64], Error> {
        Ok(&self.arm(arm)?.mean)
    }

    /// Exact posterior covariance before any exploration multiplier.
    pub fn posterior_covariance(&self, arm: usize) -> Result<&[Vec<f64>], Error> {
        Ok(&self.arm(arm)?.inverse)
    }

    fn draw(a: &Ridge, v: f64, rng: &mut Rng) -> Result<Vec<f64>, Error> {
        let lower = cholesky_lower(&a.inverse)?;
        let z: Vec<_> = (0..lower.len()).map(|_| rng.normal()).collect();
        lower
            .iter()
            .zip(&a.mean)
            .map(|(row, m)| finite(m + v * dot(row, &z)))
            .collect()
    }

    pub fn sample_theta(&mut self, arm: usize) -> Result<Vec<f64>, Error> {
        let a = self.arms.get(arm).ok_or(Error::InvalidMatch)?;
        Self::draw(a, self.v, &mut self.rng)
    }

    /// One joint draw per distinct arm, so two candidates with the same
    /// features on the same arm always have identical sampled scores.
    pub fn select(
        &mut self,
        candidates: &[ContextualMatchCandidate],
    ) -> Result<MatchmakerDecision, Error> {
        let mut draws = vec![None; self.arms.len()];
        let mut rng = self.rng.clone();
        let best = best_match(candidates, |c| {
            let a = self.arm(c.arm)?;
            c.validate(a.b.len(), 0)?;
            let theta = match &mut draws[c.arm] {
                Some(sample) => sample,
                slot @ None => slot.insert(Self::draw(a, self.v, &mut rng)?),
            };
            let x = &c.prompt_context;
            let variance = finite(dot(x, &mat_vec(&a.inverse, x)))?;
            Ok(MatchmakerDecision {
                candidate_index: 0,
                arm: c.arm,
                expected_reward: finite(dot(x, &a.mean))?,
                confidence_width: finite(self.v * variance.max(0.).sqrt())?,
                score: finite(dot(x, theta))?,
            })
        })?;
        self.rng = rng;
        Ok(best)
    }

    pub fn update(&mut self, c: &ContextualMatchCandidate, reward: f64) -> Result<(), Error> {
        let arm = self.arm(c.arm)?;
        c.validate(arm.b.len(), 0)?;
        if !reward.is_finite() {
            return Err(Error::InvalidValue);
        }
        let x: Vec<_> = c.prompt_context.iter().map(|u| u / self.sigma).collect();
        self.arms[c.arm] = arm.updated(&x, finite(reward / self.sigma)?)?;
        Ok(())
    }
}

/// Offline pseudo-regret under a linear oracle, separate from noisy
/// observations used by the learner. The baseline averages over uniform
/// candidate choices exactly.
///
/// # Sublinear regret under bounded contexts
///
/// Stack the arm coefficients and any shared block into d coordinates.
/// Assume every context has norm at most L. Put V = λI + Σ xxᵀ/s² for
/// past choices, w²(x) = xᵀV⁻¹x and B = L²/(λs²). Each chosen context
/// increases log det V by log(1 + w²/s²) ≥ w²/(s²(1+B)). Bounding the
/// final determinant by the d-th power of the mean eigenvalue gives
/// Σ w² ≤ H = s²(1+B)d log(1 + TB/d) over T rounds.
///
/// * For noiseless LinUCB use s = 1 and α ≥ √λ ‖θ‖. The ridge error
///   λV⁻¹θ gives prediction error at most αw by Cauchy–Schwarz. Optimism
///   then bounds instantaneous regret by twice the chosen bonus. Summing
///   and applying Cauchy–Schwarz gives regret ≤ 2α√(TH).
/// * For exact Thompson sampling use s = σ, v = 1, the specified Gaussian
///   prior and independent Gaussian noise. Assume menus reveal no extra
///   information about θ given past observations. Conditional on the
///   history and menu, the optimal action X* and sampled action X have
///   the same law, and X is independent of θ. With posterior mean μ,
///   conditional expected regret is E[(θ−μ)ᵀX*]. Cauchy–Schwarz bounds
///   this by √(d E[w²(X)]) since E[(θ−μ)ᵀV(θ−μ)] = d. Summing and
///   applying Cauchy–Schwarz again gives Bayesian regret ≤ √(dTH).
#[derive(Clone, Debug)]
pub struct ArenaBanditEvaluator {
    theta: Matrix,
    beta: Vec<f64>,
    rounds: u64,
    cumulative_regret: f64,
    uniform_regret: f64,
}

impl ArenaBanditEvaluator {
    /// One row of local coefficients per arm. Pass an empty shared vector
    /// for disjoint or single-arm candidate-feature benchmarks.
    pub fn new(theta: Matrix, beta: Vec<f64>) -> Result<Self, Error> {
        let d = theta.first().ok_or(Error::InvalidSize)?.len();
        for row in &theta {
            check_vector(row, d)?;
        }
        if !beta.is_empty() {
            check_vector(&beta, beta.len())?;
        }
        Ok(Self {
            theta,
            beta,
            rounds: 0,
            cumulative_regret: 0.,
            uniform_regret: 0.,
        })
    }

    pub fn expected_reward(&self, c: &ContextualMatchCandidate) -> Result<f64, Error> {
        let theta = self.theta.get(c.arm).ok_or(Error::InvalidMatch)?;
        c.validate(theta.len(), self.beta.len())?;
        finite(dot(theta, &c.prompt_context) + dot(&self.beta, &c.shared_context))
    }

    /// Record one decision and return its oracle mean reward.
    pub fn record(
        &mut self,
        candidates: &[ContextualMatchCandidate],
        decision: &MatchmakerDecision,
    ) -> Result<f64, Error> {
        let chosen = candidates
            .get(decision.candidate_index)
            .ok_or(Error::InvalidSize)?;
        if chosen.arm != decision.arm {
            return Err(Error::InvalidMatch);
        }
        let reward = self.expected_reward(chosen)?;
        let mut best = reward;
        let mut mean = 0.;
        for c in candidates {
            let mu = self.expected_reward(c)?;
            best = best.max(mu);
            mean += mu / candidates.len() as f64;
        }
        let regret = finite(self.cumulative_regret + (best - reward))?;
        let uniform = finite(self.uniform_regret + finite(best - mean)?.max(0.))?;
        self.rounds = self.rounds.checked_add(1).ok_or(Error::NumericalLimit)?;
        self.cumulative_regret = regret;
        self.uniform_regret = uniform;
        Ok(reward)
    }

    pub fn rounds(&self) -> u64 {
        self.rounds
    }
    pub fn cumulative_regret(&self) -> f64 {
        self.cumulative_regret
    }
    pub fn uniform_regret(&self) -> f64 {
        self.uniform_regret
    }
}

/// Domain weights form a probability vector. Difficulty includes the effect
/// of any added constraints, distractors or composition steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptGenome {
    pub id: usize,
    pub difficulty: f64,
    pub discrimination: f64,
    pub domain_weights: Vec<f64>,
    pub complexity_depth: usize,
    pub adversarial_pressure: f64,
    pub generation: usize,
    pub parent_ids: Vec<usize>,
    pub mutation_tag: Option<MutationOperator>,
}

impl PromptGenome {
    fn validate(&self, domains: usize) -> Result<(), Error> {
        check_vector(&self.domain_weights, domains)?;
        if !self.difficulty.is_finite()
            || !positive(self.discrimination)
            || !(0.0..=1.0).contains(&self.adversarial_pressure)
            || self.domain_weights.iter().any(|&w| w < 0.)
            || (self.domain_weights.iter().sum::<f64>() - 1.).abs() > 1e-10
        {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }

    // Compress unbounded coordinates before measuring Euclidean distance.
    // Lineage and identifiers deliberately do not create novelty.
    fn distance(&self, other: &Self) -> f64 {
        let gap = |x: f64, y: f64| ((x.atan() - y.atan()) / std::f64::consts::PI).powi(2);
        let domains: f64 = self
            .domain_weights
            .iter()
            .zip(&other.domain_weights)
            .map(|(x, y)| (x - y).powi(2))
            .sum();
        (domains
            + gap(self.difficulty, other.difficulty)
            + gap(self.discrimination, other.discrimination)
            + gap(self.complexity_depth as f64, other.complexity_depth as f64)
            + (self.adversarial_pressure - other.adversarial_pressure).powi(2))
        .sqrt()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCapabilityProfile {
    pub id: usize,
    /// Domain-specific offsets from the model's overall rating.
    pub skill_vector: Vec<f64>,
    pub base_ability: f64,
}

impl ModelCapabilityProfile {
    fn validate(&self, domains: usize) -> Result<(), Error> {
        check_vector(&self.skill_vector, domains)?;
        if !self.base_ability.is_finite() {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }

    fn ability(&self, prompt: &PromptGenome) -> Result<f64, Error> {
        finite(self.base_ability + dot(&self.skill_vector, &prompt.domain_weights))
    }
}

// Evaluate both tails to retain information even when sigmoid(z) rounds to 1.
fn irt_response(
    model: &ModelCapabilityProfile,
    prompt: &PromptGenome,
) -> Result<(f64, f64), Error> {
    let d = model.skill_vector.len();
    model.validate(d)?;
    prompt.validate(d)?;
    let z = finite(prompt.discrimination * (model.ability(prompt)? - prompt.difficulty))?;
    Ok((sigmoid(z), sigmoid(-z)))
}

/// 2PL with log odds a (base ability + domain-weighted skill − difficulty).
pub fn irt_pass_probability(
    model: &ModelCapabilityProfile,
    prompt: &PromptGenome,
) -> Result<f64, Error> {
    Ok(irt_response(model, prompt)?.0)
}

/// Information about the model's base ability in one Bernoulli response.
pub fn irt_prompt_fisher_info(
    model: &ModelCapabilityProfile,
    prompt: &PromptGenome,
) -> Result<f64, Error> {
    let (p, q) = irt_response(model, prompt)?;
    finite((prompt.discrimination * p) * (prompt.discrimination * q))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MutationOperator {
    TightenConstraints,
    CompositionalChain,
    AdversarialDistractor,
    BoundaryStress,
    DomainCrossover,
}

impl MutationOperator {
    fn apply(
        self,
        child: &mut PromptGenome,
        mate: &PromptGenome,
        pool: &ModelPool<'_>,
        target: f64,
        step: f64,
        rng: &mut Rng,
    ) -> Result<(), Error> {
        use MutationOperator::*;
        match self {
            TightenConstraints => {
                child.difficulty += step;
                child.discrimination += step.min((4. - child.discrimination).max(0.));
            }
            CompositionalChain => {
                child.complexity_depth = child
                    .complexity_depth
                    .checked_add(1)
                    .ok_or(Error::NumericalLimit)?;
                child.difficulty += 0.5 * step;
            }
            AdversarialDistractor => {
                let mix = 0.4 + 0.4 * rng.uniform();
                for w in &mut child.domain_weights {
                    *w *= 1. - mix;
                }
                child.domain_weights[pool.weak_domain] += mix;
                child.adversarial_pressure += (1. - child.adversarial_pressure) * mix;
                // Challenge the leader just above its ability in this niche.
                child.difficulty = pool.models[pool.top].ability(child)? + step;
            }
            BoundaryStress => child.difficulty = target + step * (2. * rng.uniform() - 1.),
            DomainCrossover => {
                child.parent_ids.push(mate.id);
                let mix = 0.2 + 0.6 * rng.uniform();
                for (w, m) in child.domain_weights.iter_mut().zip(&mate.domain_weights) {
                    *w = (1. - mix) * *w + mix * m;
                }
                child.discrimination =
                    (1. - mix) * child.discrimination + mix * mate.discrimination;
                child.difficulty =
                    0.5 * child.difficulty + 0.5 * mate.difficulty + step * (mix - 0.5);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EvolutionaryCurriculumConfig {
    pub seed: u64,
    pub elite_count: usize,
    pub tournament_size: usize,
    pub mutation_scale: f64,
    /// Fraction of the gap to the current pool's mean ability closed per generation.
    pub target_rate: f64,
    pub zpd_weight: f64,
    pub adversarial_weight: f64,
    pub diversity_weight: f64,
}

impl Default for EvolutionaryCurriculumConfig {
    fn default() -> Self {
        Self {
            seed: 0,
            elite_count: 1,
            tournament_size: 2,
            mutation_scale: 0.4,
            target_rate: 0.5,
            zpd_weight: 1.,
            adversarial_weight: 0.75,
            diversity_weight: 0.35,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PromptFitness {
    pub mean_fisher: f64,
    pub peak_fisher: f64,
    pub pass_rate_variance: f64,
    pub discriminability: f64,
    pub adversarial: f64,
    pub inversion: bool,
    pub novelty: f64,
    pub total: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurriculumTelemetry {
    pub generation: usize,
    pub mean_discriminability: f64,
    pub peak_discriminability: f64,
    /// Population mean of nearest-neighbor distances.
    pub diversity_index: f64,
    pub mean_adversarial: f64,
    /// Fraction where a lower-rated rival is favored to pass and the
    /// top-rated model is favored to fail.
    pub adversarial_discovery_rate: f64,
    pub difficulty_target: f64,
    pub difficulty_frontier: f64,
    pub difficulty_frontier_shift: f64,
    pub elite_prompts: Vec<PromptGenome>,
}

struct ModelPool<'a> {
    models: &'a [ModelCapabilityProfile],
    top: usize,
    weak_domain: usize,
    mean_ability: f64,
}

impl<'a> ModelPool<'a> {
    fn new(models: &'a [ModelCapabilityProfile], domains: usize) -> Result<Self, Error> {
        if models.len() < 2 {
            return Err(Error::InvalidSize);
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut top = 0;
        let mut mean_ability = 0.;
        for (i, model) in models.iter().enumerate() {
            model.validate(domains)?;
            if !ids.insert(model.id) {
                return Err(Error::InvalidValue);
            }
            if model.base_ability > models[top].base_ability {
                top = i;
            }
            let avg_skill = model.skill_vector.iter().sum::<f64>() / domains as f64;
            mean_ability += (model.base_ability + avg_skill) / models.len() as f64;
        }
        // Target the domain with the largest rival advantage.
        let mut weak_domain = 0;
        let mut largest = f64::NEG_INFINITY;
        for model in models.iter().filter(|m| m.id != models[top].id) {
            for (j, &skill) in model.skill_vector.iter().enumerate() {
                let advantage = finite(
                    skill - models[top].skill_vector[j] + model.base_ability
                        - models[top].base_ability,
                )?;
                if advantage > largest {
                    largest = advantage;
                    weak_domain = j;
                }
            }
        }
        Ok(Self {
            models,
            top,
            weak_domain,
            mean_ability: finite(mean_ability)?,
        })
    }

    fn fitness(
        &self,
        prompt: &PromptGenome,
        novelty: f64,
        cfg: EvolutionaryCurriculumConfig,
    ) -> Result<PromptFitness, Error> {
        let mut mean_fisher = 0.;
        let mut peak_fisher = 0_f64;
        let (mut mean, mut m2) = (0., 0.);
        let (mut top_pass, mut top_fail, mut best_rival) = (0., 0., 0_f64);
        for (i, model) in self.models.iter().enumerate() {
            let (p, q) = irt_response(model, prompt)?;
            let info = finite((prompt.discrimination * p) * (prompt.discrimination * q))?;
            mean_fisher += info / self.models.len() as f64;
            peak_fisher = peak_fisher.max(info);
            let delta = p - mean;
            mean += delta / (i + 1) as f64;
            m2 += delta * (p - mean);
            if i == self.top {
                (top_pass, top_fail) = (p, q);
            } else if model.base_ability < self.models[self.top].base_ability {
                best_rival = best_rival.max(p);
            }
        }
        let pass_rate_variance = m2 / self.models.len() as f64;
        // Saturate Fisher information so steep slopes cannot swamp the
        // cross-model separation, inversion and crowding terms.
        let info = 0.5 * mean_fisher + 0.5 * peak_fisher;
        let discriminability = info / (1. + info) + pass_rate_variance;
        let adversarial = 0.5 * (top_fail * best_rival + (best_rival - top_pass).max(0.));
        let total = finite(
            cfg.zpd_weight * discriminability
                + cfg.adversarial_weight * adversarial
                + cfg.diversity_weight * novelty,
        )?;
        Ok(PromptFitness {
            mean_fisher,
            peak_fisher,
            pass_rate_variance,
            discriminability,
            adversarial,
            inversion: top_pass < 0.5 && best_rival > 0.5,
            novelty,
            total,
        })
    }
}

#[derive(Debug, Clone)]
pub struct EvolutionaryCurriculumScheduler {
    config: EvolutionaryCurriculumConfig,
    population: Vec<PromptGenome>,
    generation: usize,
    last_id: usize,
    target: Option<f64>,
    rng: Rng,
}

impl EvolutionaryCurriculumScheduler {
    /// The initial population determines the population size and domain count.
    pub fn new(
        config: EvolutionaryCurriculumConfig,
        population: Vec<PromptGenome>,
    ) -> Result<Self, Error> {
        let n = population.len();
        if n < 2 {
            return Err(Error::InvalidSize);
        }
        let weights = [
            config.zpd_weight,
            config.adversarial_weight,
            config.diversity_weight,
        ];
        if !(1..n).contains(&config.elite_count)
            || !(1..=n).contains(&config.tournament_size)
            || !positive(config.mutation_scale)
            || !positive(config.target_rate)
            || config.target_rate > 1.
            || weights.iter().any(|&x| x < 0.)
            || !positive(weights.iter().sum())
        {
            return Err(Error::InvalidConfig);
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut generation = 0;
        let mut last_id = 0;
        for prompt in &population {
            prompt.validate(population[0].domain_weights.len())?;
            if !ids.insert(prompt.id) {
                return Err(Error::InvalidValue);
            }
            last_id = last_id.max(prompt.id);
            generation = generation.max(prompt.generation);
        }
        Ok(Self {
            config,
            population,
            generation,
            last_id,
            target: None,
            rng: Rng::new(config.seed),
        })
    }

    pub fn population(&self) -> &[PromptGenome] {
        &self.population
    }

    fn assess(
        &self,
        prompts: &[PromptGenome],
        pool: &ModelPool<'_>,
    ) -> Result<Vec<PromptFitness>, Error> {
        let mut nearest = vec![f64::INFINITY; prompts.len()];
        for (i, p) in prompts.iter().enumerate() {
            for (j, q) in prompts[..i].iter().enumerate() {
                let distance = p.distance(q);
                nearest[i] = nearest[i].min(distance);
                nearest[j] = nearest[j].min(distance);
            }
        }
        prompts
            .iter()
            .zip(nearest)
            .map(|(p, d)| pool.fitness(p, d, self.config))
            .collect()
    }

    /// Fitness in population order, without advancing the random stream.
    /// The first model with the highest base ability is the leader.
    pub fn evaluate(&self, models: &[ModelCapabilityProfile]) -> Result<Vec<PromptFitness>, Error> {
        let pool = ModelPool::new(models, self.population[0].domain_weights.len())?;
        self.assess(&self.population, &pool)
    }

    fn elites(&self, prompts: &[PromptGenome], fitness: &[PromptFitness]) -> Vec<PromptGenome> {
        let mut order: Vec<_> = (0..prompts.len()).collect();
        order.sort_by(|&i, &j| fitness[j].total.total_cmp(&fitness[i].total));
        order[..self.config.elite_count]
            .iter()
            .map(|&i| prompts[i].clone())
            .collect()
    }

    fn tournament(&self, fitness: &[PromptFitness], rng: &mut Rng) -> usize {
        let mut winner = rng.index(fitness.len());
        for _ in 1..self.config.tournament_size {
            let i = rng.index(fitness.len());
            if fitness[i].total > fitness[winner].total {
                winner = i;
            }
        }
        winner
    }

    /// Re-evaluate the parents against the current models. Preserve elites
    /// verbatim and use tournament selection with replacement for offspring.
    /// Telemetry describes the resulting population, including those elites.
    pub fn evolve_generation(
        &mut self,
        models: &[ModelCapabilityProfile],
    ) -> Result<CurriculumTelemetry, Error> {
        use MutationOperator::*;
        let pool = ModelPool::new(models, self.population[0].domain_weights.len())?;
        let fitness = self.assess(&self.population, &pool)?;
        let rate = self.config.target_rate;
        let target = finite(self.target.map_or(pool.mean_ability, |old| {
            (1. - rate) * old + rate * pool.mean_ability
        }))?;
        let generation = self
            .generation
            .checked_add(1)
            .ok_or(Error::NumericalLimit)?;
        let mut last_id = self.last_id;
        let mut rng = self.rng.clone();
        let mut next = self.elites(&self.population, &fitness);
        let operators = [
            TightenConstraints,
            CompositionalChain,
            AdversarialDistractor,
            BoundaryStress,
            DomainCrossover,
        ];
        let n = self.population.len();
        while next.len() < n {
            let i = self.tournament(&fitness, &mut rng);
            let mut j = self.tournament(&fitness, &mut rng);
            if i == j {
                j = (i + 1 + rng.index(n - 1)) % n;
            }
            let parent = &self.population[i];
            let mate = &self.population[j];
            last_id = last_id.checked_add(1).ok_or(Error::NumericalLimit)?;
            let op = operators[rng.index(operators.len())];
            let step = self.config.mutation_scale * (0.5 + rng.uniform());
            let mut child = PromptGenome {
                id: last_id,
                generation,
                parent_ids: vec![parent.id],
                mutation_tag: Some(op),
                difficulty: 0.5 * parent.difficulty + 0.5 * target,
                ..parent.clone()
            };
            op.apply(&mut child, mate, &pool, target, step, &mut rng)?;
            next.push(child);
        }
        let scores = self.assess(&next, &pool)?;
        let frontier = |prompts: &[PromptGenome]| {
            prompts
                .iter()
                .map(|p| p.difficulty)
                .fold(f64::NEG_INFINITY, f64::max)
        };
        let difficulty_frontier = frontier(&next);
        let mean = |f: fn(&PromptFitness) -> f64| scores.iter().map(f).sum::<f64>() / n as f64;
        let report = CurriculumTelemetry {
            generation,
            mean_discriminability: mean(|s| s.discriminability),
            peak_discriminability: scores.iter().map(|s| s.discriminability).fold(0., f64::max),
            diversity_index: mean(|s| s.novelty),
            mean_adversarial: mean(|s| s.adversarial),
            adversarial_discovery_rate: scores.iter().filter(|s| s.inversion).count() as f64
                / n as f64,
            difficulty_target: target,
            difficulty_frontier,
            difficulty_frontier_shift: finite(difficulty_frontier - frontier(&self.population))?,
            elite_prompts: self.elites(&next, &scores),
        };
        self.generation = generation;
        self.last_id = last_id;
        self.target = Some(target);
        self.rng = rng;
        self.population = next;
        Ok(report)
    }

    pub fn run_curriculum_evolution(
        &mut self,
        models: &[ModelCapabilityProfile],
        generations: usize,
    ) -> Result<Vec<CurriculumTelemetry>, Error> {
        (0..generations)
            .map(|_| self.evolve_generation(models))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RankPreservationMetrics {
    pub kendall_tau: f64,
    pub spearman_rho: f64,
    pub top_k_recall: f64,
    pub max_rank_displacement: f64,
    pub score_rmse: f64,
}

fn check_rankings(x: &[f64], y: &[f64]) -> Result<(), Error> {
    if x.len() < 2 {
        return Err(Error::InvalidSize);
    }
    check_vector(x, x.len())?;
    check_vector(y, x.len())
}

fn correlation(cross: f64, xx: f64, yy: f64) -> f64 {
    if xx == 0. || yy == 0. {
        return if xx == yy { 1. } else { 0. };
    }
    (cross / (xx * yy).sqrt()).clamp(-1., 1.)
}

/// Kendall's tau-b with exact ties. Equivalently, the cosine of the two
/// vectors of pairwise order signs. For rank preservation, define two
/// constant rankings to agree perfectly and just one constant to score 0.
pub fn kendall_tau_b(x: &[f64], y: &[f64]) -> Result<f64, Error> {
    check_rankings(x, y)?;
    let order = |a: f64, b: f64| i64::from(a > b) - i64::from(a < b);
    let (mut cross, mut xx, mut yy) = (0, 0, 0);
    for i in 0..x.len() {
        for j in 0..i {
            let a = order(x[i], x[j]);
            let b = order(y[i], y[j]);
            cross += a * b;
            xx += a * a;
            yy += b * b;
        }
    }
    Ok(correlation(cross as f64, xx as f64, yy as f64))
}

// Descending stable order and midranks centered on (n+1)/2.
fn centered_ranks(x: &[f64]) -> (Vec<usize>, Vec<f64>) {
    let mut order: Vec<_> = (0..x.len()).collect();
    order.sort_by(|&i, &j| x[j].partial_cmp(&x[i]).expect("finite scores"));
    let mut ranks = vec![0.; x.len()];
    let mut start = 0;
    while start < x.len() {
        let mut end = start + 1;
        while end < x.len() && x[order[end]] == x[order[start]] {
            end += 1;
        }
        for &i in &order[start..end] {
            ranks[i] = ((start + end) as f64 - x.len() as f64) / 2.;
        }
        start = end;
    }
    (order, ranks)
}

/// Pearson correlation of midranks, using the constant-ranking convention
/// of [`kendall_tau_b`].
pub fn spearman_rho(x: &[f64], y: &[f64]) -> Result<f64, Error> {
    check_rankings(x, y)?;
    let (_, a) = centered_ranks(x);
    let (_, b) = centered_ranks(y);
    Ok(correlation(dot(&a, &b), dot(&a, &a), dot(&b, &b)))
}

/// Compare aligned model scores. Displacement uses midranks. Recall uses
/// exactly `top_k` models, preferring the lower model index at cutoff ties.
pub fn rank_preservation_metrics(
    full: &[f64],
    compressed: &[f64],
    top_k: usize,
) -> Result<RankPreservationMetrics, Error> {
    let kendall_tau = kendall_tau_b(full, compressed)?;
    if top_k == 0 || top_k > full.len() {
        return Err(Error::InvalidSize);
    }
    let (original, a) = centered_ranks(full);
    let (subset, b) = centered_ranks(compressed);
    let mut top = vec![false; full.len()];
    for &i in &original[..top_k] {
        top[i] = true;
    }
    let hits = subset[..top_k].iter().filter(|&&i| top[i]).count();
    let scale = (full.len() as f64).sqrt();
    let pairs = full.iter().zip(compressed);
    let norm = pairs.clone().map(|(x, y)| x - y).fold(0., f64::hypot);
    let rmse = if norm.is_finite() {
        norm / scale
    } else {
        // A difference or the unscaled norm can overflow even when RMSE fits.
        pairs
            .map(|(x, y)| x / scale - y / scale)
            .fold(0., f64::hypot)
    };
    Ok(RankPreservationMetrics {
        kendall_tau,
        spearman_rho: correlation(dot(&a, &b), dot(&a, &a), dot(&b, &b)),
        top_k_recall: hits as f64 / top_k as f64,
        max_rank_displacement: a
            .iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs())
            .fold(0., f64::max),
        score_rmse: finite(rmse)?,
    })
}

// Lawson–Hanson active set for ||Xw - target||² + ridge ||w||², w >= 0.
// The ridge term makes every restricted normal equation positive definite.
// Both the column order and the returned weights follow selected prompt IDs.
fn importance_weights(
    scores: &[Vec<f64>],
    selected: &[usize],
    target: &[f64],
    ridge: f64,
) -> Result<Vec<f64>, Error> {
    let k = selected.len();
    let columns: Matrix = selected
        .iter()
        .map(|&j| scores.iter().map(|s| s[j]).collect())
        .collect();
    let mut gram = vec![vec![0.; k]; k];
    let mut rhs = vec![0.; k];
    for (i, col) in columns.iter().enumerate() {
        rhs[i] = finite(dot(col, target))?;
        for (j, other) in columns[..=i].iter().enumerate() {
            let value = finite(dot(col, other) + if i == j { ridge } else { 0. })?;
            gram[i][j] = value;
            gram[j][i] = value;
        }
    }

    let mut w = vec![0.; k];
    let mut free = Vec::new();
    let mut remaining = 10usize.saturating_mul(k).saturating_mul(k);
    let tolerance = 64. * f64::EPSILON * (scores.len() + k) as f64;
    loop {
        // KKT conditions: negative gradient is zero on free coefficients,
        // nonpositive at zero. Scale the tolerance separately for each row.
        let mut enter = None;
        let mut best = 0.;
        for (i, row) in gram.iter().enumerate() {
            let dual = finite(rhs[i] - dot(row, &w))?;
            let scale = row.iter().zip(&w).map(|(g, v)| (g * v).abs()).sum::<f64>() + rhs[i].abs();
            if free.contains(&i) {
                if dual.abs() > tolerance * scale {
                    return Err(Error::NoConvergence);
                }
            } else if dual > best && dual > tolerance * scale {
                best = dual;
                enter = Some(i);
            }
        }
        let Some(enter) = enter else { return Ok(w) };
        free.push(enter);
        loop {
            remaining = remaining.checked_sub(1).ok_or(Error::NoConvergence)?;
            let sub: Matrix = free
                .iter()
                .map(|&i| free.iter().map(|&j| gram[i][j]).collect())
                .collect();
            let b: Vec<_> = free.iter().map(|&i| rhs[i]).collect();
            let trial = solve_spd(&sub, &b)?;
            // Advance only as far as the first bound hit. Refit on the
            // resulting face instead of clipping the unconstrained solution.
            let mut step = 1.;
            let mut leave = None;
            for (&i, &v) in free.iter().zip(&trial) {
                if v <= 0. {
                    let t = if w[i] == 0. { 0. } else { w[i] / (w[i] - v) };
                    if t <= step {
                        step = t;
                        leave = Some(i);
                    }
                }
            }
            for (&i, &v) in free.iter().zip(&trial) {
                w[i] = finite((1. - step) * w[i] + step * v)?.max(0.);
            }
            let Some(leave) = leave else { break };
            w[leave] = 0.;
            free.retain(|&i| w[i] > 0.);
            if free.is_empty() {
                return Err(Error::NoConvergence);
            }
        }
    }
}

/// Optional calibration data. Feature and discrimination rows follow the
/// prompt columns, and ability rows follow the model rows of the benchmark.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PromptDesign {
    Features(Matrix),
    /// Multidimensional 2PL with logit a_jᵀ θ_i − b_j. For the scalar
    /// model a(θ − difficulty), supply b = a * difficulty.
    Irt {
        discriminations: Matrix,
        intercepts: Vec<f64>,
        abilities: Matrix,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkResponseMatrix {
    /// Finite scores, one row per model and one column per prompt.
    pub scores: Matrix,
    /// Absent calibration, use the empirical response column as the feature.
    #[serde(default)]
    pub design: Option<PromptDesign>,
}

impl BenchmarkResponseMatrix {
    fn dimensions(&self) -> Result<(usize, usize), Error> {
        let n = self.scores.len();
        if n < 2 {
            return Err(Error::InvalidSize);
        }
        let m = self.scores[0].len();
        for row in &self.scores {
            check_vector(row, m)?;
        }
        Ok((n, m))
    }

    /// The reference model scores are the uniform full-suite means.
    pub fn full_scores(&self) -> Result<Vec<f64>, Error> {
        let (_, m) = self.dimensions()?;
        self.scores
            .iter()
            .map(|row| finite(row.iter().sum::<f64>() / m as f64))
            .collect()
    }

    // Each I_j is rank one (possibly zero). For IRT the models have the
    // same discrimination vector, so we can sum the scalar factors first.
    fn factors(&self) -> Result<Matrix, Error> {
        let (n, m) = self.dimensions()?;
        let Some(design) = &self.design else {
            return Ok((0..m)
                .map(|j| self.scores.iter().map(|r| r[j]).collect())
                .collect());
        };
        let features = match design {
            PromptDesign::Features(x) => x,
            PromptDesign::Irt {
                discriminations, ..
            } => discriminations,
        };
        if features.len() != m {
            return Err(Error::InvalidSize);
        }
        let d = features[0].len();
        for row in features {
            check_vector(row, d)?;
        }
        let PromptDesign::Irt {
            intercepts,
            abilities,
            ..
        } = design
        else {
            return Ok(features.clone());
        };
        check_vector(intercepts, m)?;
        if abilities.len() != n {
            return Err(Error::InvalidSize);
        }
        for row in abilities {
            check_vector(row, d)?;
        }
        features
            .iter()
            .zip(intercepts)
            .map(|(a, b)| {
                if a.iter().all(|&x| x == 0.) {
                    return Err(Error::InvalidValue);
                }
                let mut info = 0.;
                for theta in abilities {
                    let t = (-finite(dot(a, theta) - b)?.abs()).exp();
                    info += t / (1. + t).powi(2);
                }
                a.iter().map(|x| finite(x * info.sqrt())).collect()
            })
            .collect()
    }

    /// Unregularized I_j. The design adds its ridge only once for the suite.
    pub fn prompt_fisher_information(&self, j: usize) -> Result<Matrix, Error> {
        let factors = self.factors()?;
        let v = factors.get(j).ok_or(Error::InvalidSize)?;
        let mut info = diagonal(v.len(), 0.);
        add_outer(&mut info, v, v);
        for row in &info {
            check_vector(row, v.len())?;
        }
        Ok(info)
    }
}

/// Both objectives are maximized. A-optimality minimizes the trace of the
/// inverse, so its objective has the opposite sign from the trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Optimality {
    DOptimal,
    AOptimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoresetConfig {
    pub criterion: Optimality,
    /// Positive ridge in M = λI + Σ I_j.
    pub lambda: f64,
    /// Positive ridge in the nonnegative least-squares fit.
    pub weight_ridge: f64,
    pub top_k: usize,
    pub exchange: bool,
    /// Optional upper limit on the size of the selected subset.
    pub max_prompts: Option<usize>,
}

impl Default for CoresetConfig {
    fn default() -> Self {
        Self {
            criterion: Optimality::DOptimal,
            lambda: 1.,
            weight_ridge: 1e-10,
            top_k: 1,
            exchange: true,
            max_prompts: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoresetSelection {
    pub indices: Vec<usize>,
    /// Coefficients aligned with indices, used directly without rescaling.
    pub weights: Vec<f64>,
    pub scores: Vec<f64>,
    pub metrics: RankPreservationMetrics,
    pub log_det: f64,
    pub inverse_trace: f64,
    pub exchanges: usize,
}

struct Information {
    inverse: Matrix,
    log_det: f64,
}

impl Information {
    fn new(factors: &[Vec<f64>], ids: &[usize], lambda: f64) -> Result<Self, Error> {
        let mut precision = diagonal(factors[0].len(), lambda);
        for &id in ids {
            add_outer(&mut precision, &factors[id], &factors[id]);
        }
        let l = cholesky_lower(&precision)?;
        let log_det = 2. * l.iter().enumerate().map(|(i, r)| r[i].ln()).sum::<f64>();
        Ok(Self {
            inverse: invert_factor(&l)?,
            log_det: finite(log_det)?,
        })
    }

    fn trace(&self) -> Result<f64, Error> {
        finite(self.inverse.iter().enumerate().map(|(i, row)| row[i]).sum())
    }

    fn objective(&self, criterion: Optimality) -> Result<f64, Error> {
        match criterion {
            Optimality::DOptimal => Ok(self.log_det),
            Optimality::AOptimal => Ok(-self.trace()?),
        }
    }

    fn gain(&self, v: &[f64], criterion: Optimality) -> Result<f64, Error> {
        let u = mat_vec(&self.inverse, v);
        let q = finite(dot(v, &u))?;
        if q < 0. {
            return Err(Error::NumericalLimit);
        }
        match criterion {
            Optimality::DOptimal => Ok(q.ln_1p()),
            Optimality::AOptimal => finite(dot(&u, &u) / (1. + q)),
        }
    }

    fn add(&mut self, v: &[f64]) -> Result<(), Error> {
        let u = mat_vec(&self.inverse, v);
        let q = finite(dot(v, &u))?;
        inverse_rank_one(&mut self.inverse, &u, 1. + q)?;
        self.log_det = finite(self.log_det + q.ln_1p())?;
        Ok(())
    }
}

struct Design<'a> {
    matrix: &'a BenchmarkResponseMatrix,
    factors: Matrix,
    full: Vec<f64>,
    config: CoresetConfig,
    limit: usize,
}

impl<'a> Design<'a> {
    fn new(matrix: &'a BenchmarkResponseMatrix, config: CoresetConfig) -> Result<Self, Error> {
        let full = matrix.full_scores()?;
        let factors = matrix.factors()?;
        let limit = config
            .max_prompts
            .unwrap_or(factors.len())
            .min(factors.len());
        if limit == 0
            || !positive(config.lambda)
            || !positive(config.weight_ridge)
            || config.top_k == 0
            || config.top_k > full.len()
        {
            return Err(Error::InvalidConfig);
        }
        Ok(Self {
            matrix,
            factors,
            full,
            config,
            limit,
        })
    }

    fn information(&self, ids: &[usize]) -> Result<Information, Error> {
        Information::new(&self.factors, ids, self.config.lambda)
    }

    // For D, inverse monotonicity makes each cached marginal an upper
    // bound. For A, diminishing returns do not hold in general, so we
    // recompute every trace reduction at every step.
    fn greedy(&self, k: usize) -> Result<Vec<usize>, Error> {
        if k == 0 || k > self.limit {
            return Err(Error::InvalidSize);
        }
        let mut info = self.information(&[])?;
        let mut candidates: Vec<_> = (0..self.factors.len())
            .map(|i| (i, f64::INFINITY))
            .collect();
        let mut ids = Vec::with_capacity(k);
        let criterion = self.config.criterion;
        for _ in 0..k {
            candidates.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            let mut best = (0, f64::NEG_INFINITY, usize::MAX);
            for (pos, (j, bound)) in candidates.iter_mut().enumerate() {
                if criterion == Optimality::DOptimal && *bound < best.1 {
                    break;
                }
                *bound = info.gain(&self.factors[*j], criterion)?;
                if *bound > best.1 || (*bound == best.1 && *j < best.2) {
                    best = (pos, *bound, *j);
                }
            }
            let (j, _) = candidates.swap_remove(best.0);
            ids.push(j);
            if ids.len() % 64 == 0 || info.add(&self.factors[j]).is_err() {
                info = self.information(&ids)?;
            }
        }
        Ok(ids)
    }

    // Remove one prompt, then price every possible insertion by one
    // matrix-vector product. Refactor each reduced matrix to avoid the
    // cancellation in a downdate at leverage close to one.
    fn refine(&self, ids: &mut [usize]) -> Result<usize, Error> {
        if !self.config.exchange || ids.len() == self.factors.len() {
            return Ok(0);
        }
        let criterion = self.config.criterion;
        let mut current = self.information(ids)?.objective(criterion)?;
        let mut count = 0;
        loop {
            let mut best = current;
            let mut change = None;
            let mut reduced = ids.to_vec();
            for pos in 0..ids.len() {
                reduced.remove(pos);
                let info = self.information(&reduced)?;
                let base = info.objective(criterion)?;
                for (j, v) in self.factors.iter().enumerate() {
                    if !ids.contains(&j) {
                        let value = base + info.gain(v, criterion)?;
                        if value > best {
                            best = value;
                            change = Some((pos, j));
                        }
                    }
                }
                reduced.insert(pos, ids[pos]);
            }
            let Some((pos, j)) = change else { break };
            if best - current <= 128. * f64::EPSILON * (1. + current.abs()) {
                break;
            }
            let old = std::mem::replace(&mut ids[pos], j);
            let next = self.information(ids)?.objective(criterion)?;
            if next <= current {
                ids[pos] = old;
                break;
            }
            current = next;
            count += 1;
        }
        Ok(count)
    }

    fn fit(&self, ids: &[usize]) -> Result<(Vec<f64>, Vec<f64>), Error> {
        if ids.len() == self.factors.len() {
            // The uncompressed reference itself has a zero-error uniform fit.
            return Ok((vec![1. / ids.len() as f64; ids.len()], self.full.clone()));
        }
        let weights = importance_weights(
            &self.matrix.scores,
            ids,
            &self.full,
            self.config.weight_ridge,
        )?;
        let scores = self
            .matrix
            .scores
            .iter()
            .map(|row| finite(ids.iter().zip(&weights).map(|(&j, w)| row[j] * w).sum()))
            .collect::<Result<_, _>>()?;
        Ok((weights, scores))
    }

    fn selection(&self, indices: Vec<usize>, exchanges: usize) -> Result<CoresetSelection, Error> {
        let (weights, scores) = self.fit(&indices)?;
        let metrics = rank_preservation_metrics(&self.full, &scores, self.config.top_k)?;
        let info = self.information(&indices)?;
        Ok(CoresetSelection {
            indices,
            weights,
            scores,
            metrics,
            log_det: info.log_det,
            inverse_trace: info.trace()?,
            exchanges,
        })
    }

    fn select(&self, k: usize) -> Result<CoresetSelection, Error> {
        let mut ids = self.greedy(k)?;
        let exchanges = self.refine(&mut ids)?;
        self.selection(ids, exchanges)
    }
}

/// Select exactly k distinct prompts by greedy experimental design and
/// optional Fedorov–Wynn exchanges, then fit nonnegative importance weights.
pub fn select_coreset(
    matrix: &BenchmarkResponseMatrix,
    k: usize,
    config: CoresetConfig,
) -> Result<CoresetSelection, Error> {
    Design::new(matrix, config)?.select(k)
}

// A pair is concordant only if some selected column orders it correctly:
// all fitted coefficients are nonnegative. Let N be the number of strict
// full-suite pairs. With C concordances and D discordances,
// tau-b = (C-D)/sqrt(N * N_compressed) <= sqrt(C/N).
// This prunes whole subtrees independently of the NNLS solution.
struct PairCoverage {
    supports: Vec<Vec<usize>>,
    // Pairs with disjoint sets of supporting prompts must consume at
    // least one distinct slot each to be concordant.
    disjoint: usize,
    // Equal supports can cover a pair only once. Keep the last occurrence
    // for the bound on any suffix, but retain every column for fitting.
    distinct: Vec<usize>,
    counts: Vec<usize>,
    covered: usize,
}

impl PairCoverage {
    fn new(design: &Design<'_>) -> Self {
        let mut supports = vec![vec![]; design.factors.len()];
        let mut used = vec![false; supports.len()];
        let mut disjoint = 0;
        let mut pairs = 0;
        for (i, &x) in design.full.iter().enumerate() {
            for (j, &y) in design.full[..i].iter().enumerate().rev() {
                if x == y {
                    continue;
                }
                let (high, low) = if x > y { (i, j) } else { (j, i) };
                let mut overlaps = false;
                for (p, support) in supports.iter_mut().enumerate() {
                    if design.matrix.scores[high][p] > design.matrix.scores[low][p] {
                        support.push(pairs);
                        overlaps |= used[p];
                    }
                }
                if !overlaps {
                    disjoint += 1;
                    for (p, support) in supports.iter().enumerate() {
                        used[p] |= support.last() == Some(&pairs);
                    }
                }
                pairs += 1;
            }
        }
        let mut unique = std::collections::BTreeSet::new();
        let distinct = (0..supports.len())
            .rev()
            .filter(|&p| unique.insert(&supports[p]))
            .collect();
        Self {
            supports,
            disjoint,
            distinct,
            counts: vec![0; pairs],
            covered: 0,
        }
    }

    fn possible(&self, start: usize, slots: usize, threshold: f64) -> bool {
        if self.counts.is_empty() || threshold <= 0. {
            return true;
        }
        let mut bound = self.covered;
        if slots > 0 {
            let mut gains: Vec<usize> = self
                .distinct
                .iter()
                .take_while(|&&p| p >= start)
                .map(|&p| {
                    self.supports[p]
                        .iter()
                        .filter(|&&i| self.counts[i] == 0)
                        .count()
                })
                .collect();
            gains.sort_unstable_by(|a, b| b.cmp(a));
            bound += gains.iter().take(slots).sum::<usize>();
        }
        if start == 0 {
            bound = bound.min(self.counts.len() - self.disjoint.saturating_sub(slots));
        }
        (bound as f64 / self.counts.len() as f64).sqrt() + 8. * f64::EPSILON >= threshold
    }

    fn search(
        &mut self,
        design: &Design<'_>,
        ids: &mut Vec<usize>,
        start: usize,
        slots: usize,
        threshold: f64,
    ) -> Result<Option<CoresetSelection>, Error> {
        if slots == 0 {
            let (_, scores) = design.fit(ids)?;
            return if kendall_tau_b(&design.full, &scores)? >= threshold {
                design.selection(ids.clone(), 0).map(Some)
            } else {
                Ok(None)
            };
        }
        for p in start..=self.supports.len() - slots {
            for &i in &self.supports[p] {
                self.covered += usize::from(self.counts[i] == 0);
                self.counts[i] += 1;
            }
            if self.possible(p + 1, slots - 1, threshold) {
                ids.push(p);
                if let Some(result) = self.search(design, ids, p + 1, slots - 1, threshold)? {
                    return Ok(Some(result));
                }
                ids.pop();
            }
            for &i in &self.supports[p] {
                self.counts[i] -= 1;
                self.covered -= usize::from(self.counts[i] == 0);
            }
        }
        Ok(None)
    }
}

/// Find the **smallest nonempty** subset meeting the requested tau-b under
/// the configured ridge NNLS scoring rule. Try the information-optimal
/// heuristic first at each size, then exhaust all unpruned alternatives.
/// No monotonicity of tau in subset size is assumed. The exact fallback is
/// combinatorial in the worst case. Use [`select_coreset`] for a fixed cost
/// design when a minimality guarantee is unnecessary.
pub fn find_minimal_coreset(
    matrix: &BenchmarkResponseMatrix,
    min_kendall_tau: f64,
    config: CoresetConfig,
) -> Result<CoresetSelection, Error> {
    if !(-1.0..=1.0).contains(&min_kendall_tau) {
        return Err(Error::InvalidConfig);
    }
    let design = Design::new(matrix, config)?;
    let mut coverage = PairCoverage::new(&design);
    for k in 1..=design.limit {
        if !coverage.possible(0, k, min_kendall_tau) {
            continue;
        }
        let preferred = design.select(k)?;
        if preferred.metrics.kendall_tau >= min_kendall_tau {
            return Ok(preferred);
        }
        if let Some(result) =
            coverage.search(&design, &mut Vec::with_capacity(k), 0, k, min_kendall_tau)?
        {
            return Ok(result);
        }
    }
    Err(Error::Unattainable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(x: f64, y: f64) {
        assert!((x - y).abs() < 1e-10, "{x} != {y}");
    }

    #[test]
    fn cholesky_recovers_known_triangular_factor() {
        let a = vec![
            vec![4., 12., -16.],
            vec![12., 37., -43.],
            vec![-16., -43., 98.],
        ];
        assert_eq!(
            cholesky_lower(&a).unwrap(),
            vec![vec![2., 0., 0.], vec![6., 1., 0.], vec![-8., 5., 3.]]
        );
    }

    #[test]
    fn inverse_is_symmetric_and_multiplies_to_identity() {
        let a = vec![vec![3., 1., 0.], vec![1., 4., 1.], vec![0., 1., 5.]];
        let inv = invert_spd(&a).unwrap();
        for (i, row) in inv.iter().enumerate() {
            for (j, col) in a.iter().enumerate() {
                close(dot(row, col), f64::from(i == j));
                assert_eq!(row[j], inv[j][i]);
            }
        }
    }

    #[test]
    fn cholesky_rejects_non_spd_and_ragged_inputs() {
        assert_eq!(cholesky_lower(&[]), Err(Error::InvalidSize));
        assert_eq!(cholesky_lower(&[vec![1.], vec![]]), Err(Error::InvalidSize));
        assert_eq!(invert_spd(&[vec![f64::NAN]]), Err(Error::InvalidValue));
        for a in [
            vec![vec![1., 2.], vec![2., 1.]],
            vec![vec![1., 1.], vec![1., 1.]],
            vec![vec![1., 0.], vec![1., 1.]],
            vec![vec![0.]],
        ] {
            assert_eq!(invert_spd(&a), Err(Error::InvalidCovariance));
        }
    }

    #[test]
    fn rank_one_updates_track_independent_dense_solves() {
        let mut rng = Rng::new(73);
        let mut a = diagonal(7, 0.5);
        let mut inv = diagonal(7, 2.);
        for step in 0..1024 {
            let x: Vec<_> = (0..7).map(|_| rng.normal()).collect();
            add_outer(&mut a, &x, &x);
            sherman_morrison_update(&mut inv, &x).unwrap();
            if step % 31 == 0 {
                for (u, v) in inv
                    .iter()
                    .flatten()
                    .zip(invert_spd(&a).unwrap().iter().flatten())
                {
                    close(*u, *v);
                }
            }
        }
    }

    #[test]
    fn rank_one_errors_leave_the_inverse_intact() {
        let mut inv = diagonal(2, 1.);
        for x in [vec![1.], vec![f64::INFINITY, 1.], vec![1e300, 1.]] {
            assert!(sherman_morrison_update(&mut inv, &x).is_err());
        }
        sherman_morrison_update(&mut inv, &[0., 0.]).unwrap();
        assert_eq!(inv, diagonal(2, 1.));
    }

    #[test]
    fn xoshiro_reference_output_and_open_uniform_interval() {
        let mut rng = Rng {
            state: [1, 2, 3, 4],
            spare: None,
        };
        assert_eq!(rng.next(), 11520);
        assert_eq!(rng.next(), 0);
        let mut seeded = Rng::new(0);
        for _ in 0..1000 {
            let u = seeded.uniform();
            assert!(0. < u && u < 1.);
        }
    }

    mod bandit {
        use super::*;

        fn candidate(arm: usize, x: &[f64]) -> ContextualMatchCandidate {
            ContextualMatchCandidate {
                arm,
                model_a: 0,
                model_b: arm + 1,
                prompt_context: x.to_vec(),
                shared_context: Vec::new(),
            }
        }

        #[test]
        fn candidate_features_use_absolute_gap_and_keep_domain_order() {
            let c =
                ContextualMatchCandidate::from_features(0, 4, 2, &[1., 0.], -3., 0.25, 2.).unwrap();
            assert_eq!(c.prompt_context, [1., 0., 3., 0.25, 2.]);
            let eval =
                ArenaBanditEvaluator::new(vec![vec![2., 3., -0.5, 4., -1.]], vec![]).unwrap();
            close(eval.expected_reward(&c).unwrap(), -0.5);
            assert!(ContextualMatchCandidate::from_features(0, 4, 2, &[1.], 0., -1., 0.).is_err());
            assert!(ContextualMatchCandidate::from_features(0, 4, 4, &[1.], 0., 1., 0.).is_err());
        }

        #[test]
        fn disjoint_exact_prior_and_posterior_ucb() {
            let mut ucb = LinUcbMatchmaker::new(LinUcbConfig {
                dimension: 2,
                alpha: 1.5,
                lambda: 4.,
                ..Default::default()
            })
            .unwrap();
            let c = candidate(0, &[3., 4.]);
            let prior = ucb.score(&c).unwrap();
            close(prior.expected_reward, 0.);
            close(prior.confidence_width, 3.75);
            ucb.update(&c, 2.).unwrap();
            let decision = ucb.score(&c).unwrap();
            close(decision.expected_reward, 50. / 29.);
            close(decision.confidence_width, 7.5 / 29_f64.sqrt());
            close(
                decision.score,
                decision.expected_reward + decision.confidence_width,
            );
            close(ucb.theta_hat(0).unwrap()[0], 6. / 29.);
            assert_eq!(ucb.theta_hat(1).unwrap(), [0., 0.]);
        }

        #[test]
        fn high_leverage_observation_rebuilds_after_diagonal_cancellation() {
            let mut ucb = LinUcbMatchmaker::new(Default::default()).unwrap();
            let c = candidate(0, &[1e10]);
            ucb.update(&c, 7.).unwrap();
            let prediction = ucb.score(&c).unwrap();
            close(prediction.expected_reward, 7.);
            close(prediction.confidence_width, 1.);
        }

        #[test]
        fn disjoint_context_changes_preferred_arm_and_ties_are_stable() {
            let mut ucb = LinUcbMatchmaker::new(Default::default()).unwrap();
            let choices = |x| [candidate(0, &[x]), candidate(1, &[x])];
            ucb.update(&choices(1.)[0], -2.).unwrap();
            ucb.update(&choices(1.)[1], 2.).unwrap();
            assert_eq!(ucb.select(&choices(1.)).unwrap().arm, 1);
            assert_eq!(ucb.select(&choices(-1.)).unwrap().arm, 0);
            let tied = ucb.select(&choices(0.)).unwrap();
            assert_eq!(tied.candidate_index, 0);
            close(tied.confidence_width, 0.);
        }

        #[test]
        fn one_arm_shares_evidence_across_many_matchings() {
            let mut ucb = LinUcbMatchmaker::new(LinUcbConfig {
                arms: 1,
                dimension: 2,
                alpha: 0.,
                ..Default::default()
            })
            .unwrap();
            let a = candidate(0, &[1., 0.]);
            let b = ContextualMatchCandidate {
                model_b: 3,
                ..candidate(0, &[0.5, 1.])
            };
            ucb.update(&a, -2.).unwrap();
            close(ucb.score(&b).unwrap().expected_reward, -0.5);
            assert_eq!(ucb.select(&[a, b]).unwrap().candidate_index, 1);
        }

        #[test]
        fn hybrid_transfers_only_shared_effect_to_unobserved_arm() {
            let mut ucb = LinUcbMatchmaker::new(LinUcbConfig {
                shared_dimension: 1,
                ..Default::default()
            })
            .unwrap();
            let mut c = ContextualMatchCandidate {
                shared_context: vec![1.],
                ..candidate(0, &[1.])
            };
            ucb.update(&c, 3.).unwrap();
            close(ucb.beta_hat()[0], 1.);
            close(ucb.theta_hat(0).unwrap()[0], 1.);
            close(ucb.score(&c).unwrap().confidence_width.powi(2), 2. / 3.);
            c.arm = 1;
            let score = ucb.score(&c).unwrap();
            close(score.expected_reward, 1.);
            close(score.confidence_width.powi(2), 5. / 3.);
        }

        #[test]
        fn hybrid_schur_matches_joint_dense_regression_through_rebuilds() {
            let mut ucb = LinUcbMatchmaker::new(LinUcbConfig {
                arms: 3,
                dimension: 2,
                shared_dimension: 2,
                alpha: 2.,
                lambda: 0.75,
            })
            .unwrap();
            let mut rng = Rng::new(987);
            let mut joint = diagonal(8, 0.75);
            let mut rhs = vec![0.; 8];
            for i in 0..400 {
                let arm = i % 3;
                let start = 2 * arm;
                let c = ContextualMatchCandidate {
                    shared_context: vec![rng.normal(), rng.normal()],
                    ..candidate(arm, &[rng.normal(), 1.])
                };
                let mut row = vec![0.; 8];
                row[start..start + 2].copy_from_slice(&c.prompt_context);
                row[6..].copy_from_slice(&c.shared_context);
                let inv = invert_spd(&joint).unwrap();
                let score = ucb.score(&c).unwrap();
                let coefficients = mat_vec(&inv, &rhs);
                close(score.expected_reward, dot(&row, &coefficients));
                close(
                    score.confidence_width,
                    2. * dot(&row, &mat_vec(&inv, &row)).sqrt(),
                );
                close(ucb.theta_hat(arm).unwrap()[0], coefficients[start]);
                close(ucb.beta_hat()[1], coefficients[7]);
                let y = rng.normal();
                add_outer(&mut joint, &row, &row);
                for (b, x) in rhs.iter_mut().zip(row) {
                    *b += y * x;
                }
                ucb.update(&c, y).unwrap();
            }
        }

        #[test]
        fn hybrid_failure_is_atomic_even_after_valid_local_calculation() {
            let mut ucb = LinUcbMatchmaker::new(LinUcbConfig {
                shared_dimension: 1,
                ..Default::default()
            })
            .unwrap();
            let mut c = ContextualMatchCandidate {
                shared_context: vec![1.],
                ..candidate(0, &[2.])
            };
            let before = ucb.score(&c).unwrap();
            c.shared_context[0] = f64::MAX;
            assert_eq!(ucb.update(&c, 7.), Err(Error::NumericalLimit));
            c.shared_context[0] = 1.;
            assert_eq!(ucb.score(&c).unwrap(), before);
        }

        #[test]
        fn thompson_noise_variance_scales_likelihood_but_leaves_prior_alone() {
            let mut ts = LinearThompsonMatchmaker::new(LinearThompsonConfig {
                lambda: 2.,
                sigma: 3.,
                ..Default::default()
            })
            .unwrap();
            let c = candidate(0, &[6.]);
            close(ts.posterior_covariance(0).unwrap()[0][0], 0.5);
            ts.update(&c, 9.).unwrap();
            close(ts.posterior_mean(0).unwrap()[0], 1.);
            close(ts.posterior_covariance(0).unwrap()[0][0], 1. / 6.);
            close(ts.posterior_covariance(1).unwrap()[0][0], 0.5);
            close(ts.select(&[c]).unwrap().confidence_width.powi(2), 6.);
        }

        #[test]
        fn thompson_empirical_joint_posterior_including_negative_covariance() {
            let mut ts = LinearThompsonMatchmaker::new(LinearThompsonConfig {
                dimension: 2,
                seed: 414,
                ..Default::default()
            })
            .unwrap();
            ts.update(&candidate(0, &[1., 1.]), 3.).unwrap();
            let mut mean = [0.; 2];
            let mut cov = diagonal(2, 0.);
            let n = 30_000;
            for _ in 0..n {
                let draw = ts.sample_theta(0).unwrap();
                let residual = [draw[0] - 1., draw[1] - 1.];
                for (m, x) in mean.iter_mut().zip(residual) {
                    *m += x / n as f64;
                }
                add_outer(&mut cov, &residual, &residual);
            }
            for (i, row) in cov.iter().enumerate() {
                assert!(mean[i].abs() < 0.02);
                for (j, value) in row.iter().enumerate() {
                    let expected = if i == j { 2. / 3. } else { -1. / 3. };
                    assert!((value / n as f64 - expected).abs() < 0.025);
                }
            }
        }

        #[test]
        fn thompson_seed_and_exploration_multiplier_are_reproducible() {
            let cfg = LinearThompsonConfig {
                seed: 17,
                ..Default::default()
            };
            let mut a = LinearThompsonMatchmaker::new(cfg).unwrap();
            let mut b =
                LinearThompsonMatchmaker::new(LinearThompsonConfig { v: 2., ..cfg }).unwrap();
            let mut other =
                LinearThompsonMatchmaker::new(LinearThompsonConfig { seed: 18, ..cfg }).unwrap();
            for _ in 0..20 {
                let value = a.sample_theta(1).unwrap()[0];
                close(b.sample_theta(1).unwrap()[0], 2. * value);
                assert_ne!(other.sample_theta(1).unwrap()[0], value);
            }
        }

        #[test]
        fn thompson_draws_once_per_distinct_arm() {
            let mut a = LinearThompsonMatchmaker::new(Default::default()).unwrap();
            let mut b = a.clone();
            let c = candidate(0, &[1.]);
            let d = candidate(1, &[2.]);
            let best = a.select(&[c.clone(), c.clone(), d.clone()]).unwrap();
            let reference = b.select(&[c, d]).unwrap();
            close(best.score, reference.score);
            assert_ne!(best.candidate_index, 1);
            assert_eq!(a.sample_theta(0).unwrap(), b.sample_theta(0).unwrap());
        }

        #[test]
        fn thompson_switches_after_learning_signed_context() {
            let mut ts = LinearThompsonMatchmaker::new(LinearThompsonConfig {
                sigma: 0.01,
                ..Default::default()
            })
            .unwrap();
            ts.update(&candidate(0, &[1.]), -1.).unwrap();
            ts.update(&candidate(1, &[1.]), 1.).unwrap();
            for sign in [1., -1., 1., -1.] {
                let best = ts
                    .select(&[candidate(0, &[sign]), candidate(1, &[sign])])
                    .unwrap();
                assert_eq!(best.arm, usize::from(sign > 0.));
            }
        }

        // Actual pulls have Gaussian noise. Pseudo-regret always compares
        // expected rewards against the instantaneous oracle on the same menu.
        fn regret_curve(
            mut play: impl FnMut(&mut ArenaBanditEvaluator, &[ContextualMatchCandidate], f64),
        ) {
            let mut eval =
                ArenaBanditEvaluator::new(vec![vec![0.1, 0.6], vec![-0.1, -0.6]], vec![]).unwrap();
            let mut noise = Rng::new(456);
            let mut early = 0.;
            for t in 0..4096 {
                let x = [1., if t % 2 == 0 { -1. } else { 1. }];
                let choices = [candidate(0, &x), candidate(1, &x)];
                play(&mut eval, &choices, 0.5 * noise.normal());
                if t == 255 {
                    early = eval.cumulative_regret();
                }
            }
            assert_eq!(eval.rounds(), 4096);
            assert!(early > 0.);
            // Sixteenfold increase in horizon, at most fourfold regret.
            assert!(eval.cumulative_regret() <= 4. * early);
            assert!(eval.cumulative_regret() < 0.05 * eval.uniform_regret());
        }

        #[test]
        fn linucb_contextual_regret_grows_slower_than_uniform() {
            let mut ucb = LinUcbMatchmaker::new(LinUcbConfig {
                dimension: 2,
                alpha: 1.5,
                ..Default::default()
            })
            .unwrap();
            regret_curve(|eval, choices, noise| {
                let d = ucb.select(choices).unwrap();
                let reward = eval.record(choices, &d).unwrap();
                ucb.update(&choices[d.candidate_index], reward + noise)
                    .unwrap();
            });
        }

        #[test]
        fn thompson_contextual_regret_grows_slower_than_uniform() {
            let mut ts = LinearThompsonMatchmaker::new(LinearThompsonConfig {
                dimension: 2,
                sigma: 0.5,
                seed: 97,
                ..Default::default()
            })
            .unwrap();
            regret_curve(|eval, choices, noise| {
                let d = ts.select(choices).unwrap();
                let reward = eval.record(choices, &d).unwrap();
                ts.update(&choices[d.candidate_index], reward + noise)
                    .unwrap();
            });
        }

        #[test]
        fn hybrid_regret_is_bounded_by_the_sum_of_exploration_bonuses() {
            let mut rng = Rng::new(768);
            let mut eval =
                ArenaBanditEvaluator::new(vec![vec![0.4], vec![-0.2]], vec![-0.6]).unwrap();
            let mut ucb = LinUcbMatchmaker::new(LinUcbConfig {
                shared_dimension: 1,
                ..Default::default()
            })
            .unwrap();
            // ||theta|| < 1 and ||x||² <= 2, so alpha = lambda = 1 suffice.
            let mut squared = 0.;
            for t in 1..=512 {
                let menu: Vec<_> = (0..2)
                    .map(|arm| ContextualMatchCandidate {
                        shared_context: vec![rng.uniform()],
                        ..candidate(arm, &[2. * rng.uniform() - 1.])
                    })
                    .collect();
                let choice = ucb.select(&menu).unwrap();
                let before = eval.cumulative_regret();
                let reward = eval.record(&menu, &choice).unwrap();
                assert!(eval.cumulative_regret() - before <= 2. * choice.confidence_width);
                squared += choice.confidence_width.powi(2);
                assert!(squared <= 9. * (1. + 2. * t as f64 / 3.).ln());
                assert!(eval.cumulative_regret() <= 2. * (t as f64 * squared).sqrt());
                ucb.update(&menu[choice.candidate_index], reward).unwrap();
            }
        }

        #[test]
        fn evaluator_counts_hybrid_pseudo_regret_and_exact_uniform_baseline() {
            let mut eval = ArenaBanditEvaluator::new(vec![vec![1.], vec![-2.]], vec![0.5]).unwrap();
            let choices = [
                ContextualMatchCandidate {
                    shared_context: vec![1.],
                    ..candidate(0, &[1.])
                },
                ContextualMatchCandidate {
                    shared_context: vec![3.],
                    ..candidate(1, &[-1.])
                },
            ];
            let ucb = LinUcbMatchmaker::new(LinUcbConfig {
                shared_dimension: 1,
                alpha: 0.,
                ..Default::default()
            })
            .unwrap();
            let mut decision = ucb.select(&choices).unwrap();
            close(eval.record(&choices, &decision).unwrap(), 1.5);
            close(eval.cumulative_regret(), 2.);
            close(eval.uniform_regret(), 1.);
            decision.arm = 1;
            assert_eq!(eval.record(&choices, &decision), Err(Error::InvalidMatch));
            assert_eq!(eval.rounds(), 1);
            close(eval.cumulative_regret(), 2.);
        }

        #[test]
        fn rejects_invalid_priors_sizes_and_noise() {
            for lambda in [-1., 0., f64::NAN, f64::INFINITY] {
                assert!(LinUcbMatchmaker::new(LinUcbConfig {
                    lambda,
                    ..Default::default()
                })
                .is_err());
                assert!(LinearThompsonMatchmaker::new(LinearThompsonConfig {
                    lambda,
                    ..Default::default()
                })
                .is_err());
                assert!(LinearThompsonMatchmaker::new(LinearThompsonConfig {
                    sigma: lambda,
                    ..Default::default()
                })
                .is_err());
            }
            assert!(LinUcbMatchmaker::new(LinUcbConfig {
                shared_dimension: usize::MAX,
                ..Default::default()
            })
            .is_err());
            assert!(LinUcbMatchmaker::new(LinUcbConfig {
                alpha: -0.01,
                ..Default::default()
            })
            .is_err());
            assert!(LinearThompsonMatchmaker::new(LinearThompsonConfig {
                arms: 0,
                ..Default::default()
            })
            .is_err());
            assert!(LinearThompsonMatchmaker::new(LinearThompsonConfig {
                v: 0.,
                ..Default::default()
            })
            .is_err());
        }

        #[test]
        fn rejected_candidates_do_not_consume_randomness_or_change_model() {
            let mut ts = LinearThompsonMatchmaker::new(Default::default()).unwrap();
            let mut control = ts.clone();
            let good = candidate(0, &[1.]);
            for bad in [
                candidate(2, &[1.]),
                candidate(1, &[1., 0.]),
                candidate(1, &[f64::NAN]),
                ContextualMatchCandidate {
                    model_b: 0,
                    ..good.clone()
                },
                ContextualMatchCandidate {
                    shared_context: vec![1.],
                    ..good.clone()
                },
            ] {
                assert!(ts.select(&[good.clone(), bad]).is_err());
            }
            assert!(ts.update(&good, f64::INFINITY).is_err());
            let choices = [good, candidate(1, &[2.])];
            assert_eq!(
                ts.select(&choices).unwrap(),
                control.select(&choices).unwrap()
            );
        }

        #[test]
        fn empty_menus_and_mismatched_oracles_are_errors() {
            let mut ucb = LinUcbMatchmaker::new(Default::default()).unwrap();
            assert_eq!(ucb.select(&[]), Err(Error::InvalidSize));
            assert!(ucb.update(&candidate(0, &[1.]), f64::NAN).is_err());
            assert!(ucb.update(&candidate(9, &[1.]), 1.).is_err());
            assert!(ArenaBanditEvaluator::new(vec![vec![1.], vec![]], vec![]).is_err());
            assert!(ArenaBanditEvaluator::new(vec![vec![1.]], vec![f64::NAN]).is_err());
            assert!(ucb.theta_hat(2).is_err());
        }

        #[test]
        fn bandit_inputs_and_decision_round_trip_as_json() {
            let cfg = LinearThompsonConfig {
                seed: u64::MAX,
                ..Default::default()
            };
            let c = candidate(0, &[1.]);
            let ucb = LinUcbConfig::default();
            let decision = LinUcbMatchmaker::new(ucb).unwrap().score(&c).unwrap();
            let inputs = (cfg, c, ucb, decision);
            let json = serde_json::to_string(&inputs).unwrap();
            let decoded: (
                LinearThompsonConfig,
                ContextualMatchCandidate,
                LinUcbConfig,
                MatchmakerDecision,
            ) = serde_json::from_str(&json).unwrap();
            assert_eq!(inputs, decoded);
        }
    }

    mod curriculum {
        use super::*;

        fn prompt(id: usize, difficulty: f64, w: f64) -> PromptGenome {
            PromptGenome {
                id,
                difficulty,
                discrimination: 2.,
                domain_weights: vec![w, 1. - w],
                complexity_depth: 1,
                adversarial_pressure: 0.,
                generation: 0,
                parent_ids: vec![],
                mutation_tag: None,
            }
        }

        fn models() -> Vec<ModelCapabilityProfile> {
            [(1.5, [-2., 1.5]), (0., [1.5, -1.]), (-0.75, [0., 0.])]
                .into_iter()
                .enumerate()
                .map(|(id, (base_ability, skills))| ModelCapabilityProfile {
                    id,
                    base_ability,
                    skill_vector: skills.to_vec(),
                })
                .collect()
        }

        fn scheduler() -> EvolutionaryCurriculumScheduler {
            let population = (0..48).map(|i| prompt(i, -10., i as f64 / 64.)).collect();
            EvolutionaryCurriculumScheduler::new(Default::default(), population).unwrap()
        }

        #[test]
        fn irt_uses_projected_skill_and_discrimination() {
            let model = &models()[0];
            // Effective ability is 1.5 + 0.5*(-2 + 1.5) = 1.25.
            close(
                irt_pass_probability(model, &prompt(0, 1.25, 0.5)).unwrap(),
                0.5,
            );
            close(
                irt_pass_probability(model, &prompt(0, 0.75, 0.5)).unwrap(),
                1. / (1. + (-1_f64).exp()),
            );
            assert!(irt_pass_probability(model, &prompt(0, 0.75, 1.)).unwrap() < 0.5);
        }

        #[test]
        fn information_peaks_at_half_with_quadratic_slope() {
            let model = &models()[0];
            for a in [0.5, 1., 3., 10.] {
                let mut p = prompt(0, -0.5, 1.);
                p.discrimination = a;
                let peak = irt_prompt_fisher_info(model, &p).unwrap();
                close(peak, a * a / 4.);
                for d in [-12., -1., 0., 9.] {
                    p.difficulty = d;
                    let prob = irt_pass_probability(model, &p).unwrap();
                    let info = irt_prompt_fisher_info(model, &p).unwrap();
                    close(info, a * a * prob * (1. - prob));
                    assert!((0. ..peak).contains(&info));
                }
            }
        }

        #[test]
        fn information_preserves_small_logistic_tails() {
            let model = &models()[0];
            let easy = prompt(0, -20.5, 1.);
            let hard = prompt(0, 19.5, 1.);
            assert_eq!(irt_pass_probability(model, &easy).unwrap(), 1.);
            let info = irt_prompt_fisher_info(model, &easy).unwrap();
            assert!(info > 0.);
            assert_eq!(info, irt_prompt_fisher_info(model, &hard).unwrap());
        }

        #[test]
        fn irt_rejects_bad_slopes_weights_and_dimensions() {
            let model = &models()[0];
            let mut p = prompt(0, 0., 0.);
            p.discrimination = 0.;
            assert_eq!(irt_pass_probability(model, &p), Err(Error::InvalidValue));
            for w in [vec![0., 0.], vec![f64::NAN, 1.], vec![1.5, -0.5], vec![1.]] {
                let mut p = prompt(0, 0., 0.);
                p.domain_weights = w;
                assert!(irt_prompt_fisher_info(model, &p).is_err());
            }
        }

        #[test]
        fn trivial_and_impossible_prompts_lose_to_the_frontier() {
            let prompts = vec![
                prompt(0, -1000., 1.),
                prompt(1, 1000., 1.),
                prompt(2, 0., 1.),
            ];
            let scores = EvolutionaryCurriculumScheduler::new(Default::default(), prompts)
                .unwrap()
                .evaluate(&models())
                .unwrap();
            for s in &scores[..2] {
                close(s.discriminability, 0.);
                close(s.adversarial, 0.);
            }
            let s = scores[2];
            assert!(s.mean_fisher > 0. && s.peak_fisher > s.mean_fisher);
            assert!(s.pass_rate_variance > 0. && s.inversion);
            assert!(s.total > scores[0].total && s.total > scores[1].total);
        }

        #[test]
        fn niche_distance_ignores_lineage_and_rewards_isolation() {
            let prompts = vec![prompt(0, 0., 0.), prompt(1, 0., 0.), prompt(2, 0., 1.)];
            let cfg = EvolutionaryCurriculumConfig {
                zpd_weight: 0.,
                adversarial_weight: 0.,
                ..Default::default()
            };
            let fitness = EvolutionaryCurriculumScheduler::new(cfg, prompts)
                .unwrap()
                .evaluate(&models())
                .unwrap();
            close(fitness[0].total, 0.);
            close(fitness[1].novelty, 0.);
            close(fitness[2].novelty, 2_f64.sqrt());
            close(fitness[2].total, cfg.diversity_weight * 2_f64.sqrt());
        }

        fn mutation(op: MutationOperator) -> (PromptGenome, Vec<PromptGenome>, f64) {
            let mut state = scheduler();
            let old = state.population().to_vec();
            let report = state.evolve_generation(&models()).unwrap();
            let child = state
                .population()
                .iter()
                .find(|p| p.mutation_tag == Some(op))
                .unwrap();
            assert_eq!(child.generation, 1);
            assert!(child.id >= old.len());
            let parents = child.parent_ids.iter().map(|&i| old[i].clone()).collect();
            (child.clone(), parents, report.difficulty_target)
        }

        #[test]
        fn tighter_constraints_raise_slope_and_difficulty() {
            let (child, parents, _) = mutation(MutationOperator::TightenConstraints);
            assert!(child.discrimination > parents[0].discrimination);
            assert!(child.difficulty > parents[0].difficulty);
        }

        #[test]
        fn composition_increments_depth_and_retains_domains() {
            let (child, parents, _) = mutation(MutationOperator::CompositionalChain);
            assert_eq!(child.complexity_depth, parents[0].complexity_depth + 1);
            assert_eq!(child.domain_weights, parents[0].domain_weights);
        }

        #[test]
        fn distractor_targets_the_leaders_weak_domain() {
            let (child, parents, _) = mutation(MutationOperator::AdversarialDistractor);
            assert!(child.adversarial_pressure > parents[0].adversarial_pressure);
            assert!(child.domain_weights[0] > parents[0].domain_weights[0]);
            assert!(irt_pass_probability(&models()[0], &child).unwrap() < 0.5);
        }

        #[test]
        fn boundary_stress_moves_from_trivial_to_near_target() {
            let (child, _, target) = mutation(MutationOperator::BoundaryStress);
            assert!((child.difficulty - target).abs() <= 0.6);
        }

        #[test]
        fn crossover_mixes_two_distinct_parents_on_the_simplex() {
            let (child, parents, _) = mutation(MutationOperator::DomainCrossover);
            assert_eq!(parents.len(), 2);
            assert_ne!(parents[0].id, parents[1].id);
            let x = parents[0].domain_weights[0];
            let y = parents[1].domain_weights[0];
            assert!(x.min(y) < child.domain_weights[0] && child.domain_weights[0] < x.max(y));
            close(child.domain_weights.iter().sum(), 1.);
        }

        #[test]
        fn elite_is_carried_verbatim_and_frontier_shifts_telescope() {
            let mut state = scheduler();
            let first = state.evolve_generation(&models()).unwrap();
            let second = state.evolve_generation(&models()).unwrap();
            assert_eq!(state.population()[0], first.elite_prompts[0]);
            close(
                first.difficulty_frontier_shift + second.difficulty_frontier_shift,
                second.difficulty_frontier + 10.,
            );
        }

        #[test]
        fn evolution_improves_discrimination_and_discovers_inversions() {
            let mut state = scheduler();
            let history = state.run_curriculum_evolution(&models(), 16).unwrap();
            let start = &history[0];
            let end = history.last().unwrap();
            assert_eq!(end.generation, 16);
            assert!(end.mean_discriminability > start.mean_discriminability + 0.1);
            assert!(end.peak_discriminability > start.peak_discriminability);
            assert!(end.mean_adversarial > start.mean_adversarial + 0.1);
            assert!(end.adversarial_discovery_rate > start.adversarial_discovery_rate);
        }

        #[test]
        fn identical_initial_genomes_escape_crowding_and_do_not_collapse() {
            let clones = (0..24).map(|i| prompt(i, 0., 0.5)).collect();
            let mut state =
                EvolutionaryCurriculumScheduler::new(Default::default(), clones).unwrap();
            let history = state.run_curriculum_evolution(&models(), 40).unwrap();
            assert!(history.iter().all(|h| h.diversity_index > 0.01));
            let final_scores = state.evaluate(&models()).unwrap();
            assert!(final_scores.iter().all(|s| s.novelty > 0.));
        }

        #[test]
        fn target_and_realized_difficulty_follow_stronger_models() {
            let mut state = scheduler();
            let mut pool = models();
            let before = state
                .run_curriculum_evolution(&pool, 8)
                .unwrap()
                .pop()
                .unwrap();
            for m in &mut pool {
                m.base_ability += 4.;
            }
            let after = state.run_curriculum_evolution(&pool, 8).unwrap();
            close(after[0].difficulty_target - before.difficulty_target, 2.);
            close(
                after[7].difficulty_target - before.difficulty_target,
                4. * (1. - 0.5_f64.powi(8)),
            );
            assert!(after[7].difficulty_frontier > before.difficulty_frontier + 2.);
        }

        #[test]
        fn seeded_batch_exactly_matches_sequential_updates() {
            let mut a = scheduler();
            let mut b = scheduler();
            for h in a.run_curriculum_evolution(&models(), 5).unwrap() {
                assert_eq!(b.evolve_generation(&models()).unwrap(), h);
            }
            assert_eq!(a.population(), b.population());
        }

        #[test]
        fn invalid_pool_does_not_consume_a_generation_or_random_numbers() {
            let mut state = scheduler();
            let mut bad = models();
            bad[0].id = bad[1].id;
            assert_eq!(state.evolve_generation(&bad), Err(Error::InvalidValue));
            assert_eq!(state.evolve_generation(&bad[..1]), Err(Error::InvalidSize));
            bad[0].skill_vector.pop();
            assert_eq!(state.evolve_generation(&bad), Err(Error::InvalidSize));
            assert_eq!(
                state.evolve_generation(&models()).unwrap(),
                scheduler().evolve_generation(&models()).unwrap()
            );
        }

        #[test]
        fn invalid_configuration_duplicate_ids_and_id_overflow_fail() {
            let cfg = EvolutionaryCurriculumConfig {
                target_rate: f64::NAN,
                ..Default::default()
            };
            let prompts = scheduler().population().to_vec();
            assert_eq!(
                EvolutionaryCurriculumScheduler::new(cfg, prompts).unwrap_err(),
                Error::InvalidConfig
            );
            let p = prompt(usize::MAX, 0., 0.);
            assert_eq!(
                EvolutionaryCurriculumScheduler::new(
                    Default::default(),
                    vec![p.clone(), p.clone()]
                )
                .unwrap_err(),
                Error::InvalidValue
            );
            let mut state = EvolutionaryCurriculumScheduler::new(
                Default::default(),
                vec![p, prompt(1, 1., 0.)],
            )
            .unwrap();
            assert_eq!(
                state.evolve_generation(&models()),
                Err(Error::NumericalLimit)
            );
        }

        #[test]
        fn lineage_and_operator_json_round_trip() {
            let mut p = prompt(10, -1.25, 0.5);
            p.generation = 1;
            p.mutation_tag = Some(MutationOperator::DomainCrossover);
            p.parent_ids = vec![3, 5];
            let json = serde_json::to_string(&p).unwrap();
            assert_eq!(serde_json::from_str::<PromptGenome>(&json).unwrap(), p);
        }
    }

    mod metrics {
        use super::*;

        #[test]
        fn two_inversions_and_squared_rank_difference_six() {
            let x = [1., 2., 3., 4.];
            let y = [2., 3., 1., 4.];
            close(kendall_tau_b(&x, &y).unwrap(), 1. / 3.);
            close(spearman_rho(&x, &y).unwrap(), 0.4);
        }

        #[test]
        fn independent_ties_on_both_axes() {
            let x = [1., 1., 2., 3.];
            let y = [1., 2., 2., 0.];
            // One concordance, three discordances, one tie on each axis.
            close(kendall_tau_b(&x, &y).unwrap(), -2. / 5.);
            close(spearman_rho(&x, &y).unwrap(), -0.5);
        }

        #[test]
        fn one_tied_pair_and_unequal_denominators() {
            let x = [0., 0., 1.];
            let y = [0., 1., 2.];
            close(kendall_tau_b(&x, &y).unwrap(), 2. / 6_f64.sqrt());
            close(spearman_rho(&x, &y).unwrap(), 3_f64.sqrt() / 2.);
        }

        #[test]
        fn shared_ties_and_perfect_reversal() {
            let x = [-0., 0., 1., 1. + f64::EPSILON];
            let y = [4., 4., 3., -2.];
            close(kendall_tau_b(&x, &y).unwrap(), -1.);
            close(spearman_rho(&x, &y).unwrap(), -1.);
        }

        #[test]
        fn degenerate_rankings_have_explicit_scores() {
            for f in [kendall_tau_b, spearman_rho] {
                close(f(&[0., 0.], &[1., 1.]).unwrap(), 1.);
                close(f(&[0., 0.], &[0., 1.]).unwrap(), 0.);
                close(f(&[0., 1.], &[0., 0.]).unwrap(), 0.);
            }
        }

        #[test]
        fn recall_at_cutoff_and_fractional_displacement() {
            let m = rank_preservation_metrics(&[4., 3., 3., 1.], &[3., 1., 4., 2.], 2).unwrap();
            close(m.top_k_recall, 0.5);
            close(m.max_rank_displacement, 1.5);
            close(m.score_rmse, (7_f64 / 4.).sqrt());
        }

        #[test]
        fn rmse_avoids_overflow_squaring_residuals() {
            let m = rank_preservation_metrics(&[1e200, -1e200], &[0., 0.], 2).unwrap();
            close(m.score_rmse / 1e200, 1.);
            close(m.top_k_recall, 1.);
            let m = rank_preservation_metrics(&[f64::MAX, 0., 0., 0.], &[-f64::MAX, 0., 0., 0.], 1)
                .unwrap();
            close(m.score_rmse / f64::MAX, 1.);
        }

        #[test]
        fn invalid_rankings_and_cutoffs_are_rejected() {
            let x = [0., 1.];
            for f in [kendall_tau_b, spearman_rho] {
                assert_eq!(f(&[], &[]), Err(Error::InvalidSize));
                assert_eq!(f(&[1.], &[2.]), Err(Error::InvalidSize));
                assert_eq!(f(&x, &[1.]), Err(Error::InvalidSize));
                assert_eq!(f(&x, &[0., f64::NAN]), Err(Error::InvalidValue));
                assert_eq!(f(&[f64::INFINITY, 0.], &x), Err(Error::InvalidValue));
            }
            for k in [0, 3] {
                assert_eq!(
                    rank_preservation_metrics(&x, &x, k),
                    Err(Error::InvalidSize)
                );
            }
        }

        #[test]
        fn metrics_json_round_trip() {
            let m = rank_preservation_metrics(&[1., 0.], &[0., 1.], 1).unwrap();
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(
                serde_json::from_str::<RankPreservationMetrics>(&json).unwrap(),
                m
            );
        }

        #[test]
        fn nnls_single_column_closed_form() {
            let scores = [vec![0., 1.], vec![1., 0.5]];
            let w = importance_weights(&scores, &[1], &[0.5, 1.], 0.25).unwrap();
            close(w[0], 1. / 1.5);
        }

        #[test]
        fn nnls_refits_after_a_bound_is_hit() {
            // Column zero enters first. With both free it would be negative.
            let scores = [vec![1., 0.6], vec![0.8, 0.1]];
            let w = importance_weights(&scores, &[0, 1], &[1., 0.], 0.01).unwrap();
            assert_eq!(w[0], 0.);
            close(w[1], 0.6 / 0.38);
        }

        #[test]
        fn nnls_allocates_equally_across_identical_prompts() {
            let scores = [vec![1.; 3], vec![0.; 3]];
            let w = importance_weights(&scores, &[0, 1, 2], &[1., 0.], 0.5).unwrap();
            for weight in w {
                close(weight, 1. / 3.5);
            }
        }

        #[test]
        fn nnls_respects_selection_order_and_target_scale() {
            let scores = [vec![1., 0.], vec![0., 1.]];
            let w = importance_weights(&scores, &[1, 0], &[2e-40, 4e-40], 1.).unwrap();
            close(w[0] / 1e-40, 2.);
            close(w[1] / 1e-40, 1.);
        }

        #[test]
        fn nnls_kkt_optimality_including_inactive_columns() {
            let scores = [
                vec![1., 1., 0., 0.5],
                vec![0., 1., 1., 0.7],
                vec![0., 1., 0., 0.1],
            ];
            let target = [0.8, 0.5, 0.];
            let ridge = 0.02;
            let w = importance_weights(&scores, &[0, 1, 2, 3], &target, ridge).unwrap();
            assert!(w.contains(&0.));
            assert!(w.iter().any(|&v| v > 0.));
            for (j, &v) in w.iter().enumerate() {
                let gradient = ridge * v
                    + scores
                        .iter()
                        .zip(target)
                        .map(|(row, y)| row[j] * (dot(row, &w) - y))
                        .sum::<f64>();
                assert!(v >= 0. && gradient >= -1e-12);
                close(v * gradient, 0.);
            }
        }

        #[test]
        fn nnls_zero_design_and_numerical_overflow() {
            let zero = importance_weights(&[vec![0.]], &[0], &[1.], 1.).unwrap();
            assert_eq!(zero, [0.]);
            assert_eq!(
                importance_weights(&[vec![f64::MAX]], &[0], &[1.], 1.),
                Err(Error::NumericalLimit)
            );
        }
    }

    mod coreset {
        use super::*;

        fn with_features(features: Matrix) -> BenchmarkResponseMatrix {
            let m = features.len();
            BenchmarkResponseMatrix {
                scores: vec![vec![0.; m], vec![1.; m]],
                design: Some(PromptDesign::Features(features)),
            }
        }

        #[test]
        fn scalar_irt_aggregates_models_and_retains_the_tail() {
            let matrix = BenchmarkResponseMatrix {
                scores: vec![vec![1., 0.], vec![0., 1.]],
                design: Some(PromptDesign::Irt {
                    discriminations: vec![vec![2.], vec![1.]],
                    intercepts: vec![2., -48.],
                    abilities: vec![vec![1.], vec![1.]],
                }),
            };
            close(matrix.prompt_fisher_information(0).unwrap()[0][0], 2.);
            let tail = matrix.prompt_fisher_information(1).unwrap()[0][0];
            close(tail / (-49_f64).exp(), 2.);
        }

        #[test]
        fn multivariate_irt_includes_negative_cross_terms() {
            let matrix = BenchmarkResponseMatrix {
                scores: vec![vec![1.], vec![0.]],
                design: Some(PromptDesign::Irt {
                    discriminations: vec![vec![2., -1.]],
                    intercepts: vec![0.],
                    abilities: vec![vec![1., 2.], vec![0., 3_f64.ln()]],
                }),
            };
            let info = matrix.prompt_fisher_information(0).unwrap();
            let scale = 0.25 + 3. / 16.;
            close(info[0][0], 4. * scale);
            close(info[0][1], -2. * scale);
            close(info[1][0], -2. * scale);
            close(info[1][1], scale);
        }

        #[test]
        fn feature_and_empirical_design_use_outer_products_without_double_ridge() {
            let mut matrix = with_features(vec![vec![2., 3.]]);
            assert_eq!(
                matrix.prompt_fisher_information(0).unwrap(),
                vec![vec![4., 6.], vec![6., 9.]]
            );
            matrix.design = None;
            assert_eq!(
                matrix.prompt_fisher_information(0).unwrap(),
                vec![vec![0., 0.], vec![0., 1.]]
            );
            close(
                select_coreset(&matrix, 1, CoresetConfig::default())
                    .unwrap()
                    .log_det,
                2_f64.ln(),
            );
        }

        #[test]
        fn determinant_lemma_and_trace_gains_match_dense_objectives() {
            let mut rng = Rng::new(1);
            let x: Matrix = (0..20)
                .map(|_| (0..5).map(|_| rng.normal()).collect())
                .collect();
            let mut info = Information::new(&x, &[], 0.4).unwrap();
            for (i, v) in x.iter().enumerate() {
                let exact = Information::new(&x, &(0..=i).collect::<Vec<_>>(), 0.4).unwrap();
                for criterion in [Optimality::DOptimal, Optimality::AOptimal] {
                    let gain = info.gain(v, criterion).unwrap();
                    assert!(gain >= 0.);
                    close(
                        info.objective(criterion).unwrap() + gain,
                        exact.objective(criterion).unwrap(),
                    );
                }
                info.add(v).unwrap();
                close(info.log_det, exact.log_det);
                close(info.trace().unwrap(), exact.trace().unwrap());
            }
        }

        #[test]
        fn log_det_is_monotone_with_diminishing_returns() {
            let x = vec![vec![1., 0.], vec![1., 2.], vec![0., 1.], vec![-1., 3.]];
            let mut info = Information::new(&x, &[], 1.).unwrap();
            let mut last = f64::INFINITY;
            for v in &x[..3] {
                let gain = info.gain(&x[3], Optimality::DOptimal).unwrap();
                assert!(gain < last && gain > 0.);
                last = gain;
                let before = info.log_det;
                info.add(v).unwrap();
                assert!(info.log_det > before);
            }
        }

        #[test]
        fn lazy_d_optimal_greedy_agrees_with_full_rescoring() {
            let mut rng = Rng::new(16);
            let matrix = with_features(
                (0..90)
                    .map(|_| (0..4).map(|_| rng.normal()).collect())
                    .collect(),
            );
            let design = Design::new(&matrix, CoresetConfig::default()).unwrap();
            let ids = design.greedy(72).unwrap();
            for (k, &best) in ids.iter().enumerate() {
                let info = design.information(&ids[..k]).unwrap();
                let gain = |j: usize| info.gain(&design.factors[j], Optimality::DOptimal).unwrap();
                for j in 0..design.factors.len() {
                    if !ids[..k].contains(&j) {
                        assert!(gain(j) <= gain(best) + 1e-12);
                    }
                }
            }
        }

        #[test]
        fn a_optimal_greedy_minimizes_trace_instead_of_volume() {
            let matrix = with_features(vec![vec![10., 0.], vec![9., 1.], vec![0., 1.1]]);
            let d = CoresetConfig {
                exchange: false,
                ..Default::default()
            };
            let a = CoresetConfig {
                criterion: Optimality::AOptimal,
                ..d
            };
            let by_det = select_coreset(&matrix, 2, d).unwrap();
            let by_trace = select_coreset(&matrix, 2, a).unwrap();
            assert_eq!(by_det.indices, [0, 1]);
            assert_eq!(by_trace.indices, [0, 2]);
            assert!(by_trace.inverse_trace < by_det.inverse_trace);
            assert!(by_det.log_det > by_trace.log_det);
        }

        #[test]
        fn swap_escapes_a_strict_greedy_local_choice() {
            let matrix = with_features(vec![vec![5., 0.], vec![4., 2.9], vec![4., -2.9]]);
            let greedy = select_coreset(
                &matrix,
                2,
                CoresetConfig {
                    exchange: false,
                    ..Default::default()
                },
            )
            .unwrap();
            let refined = select_coreset(&matrix, 2, CoresetConfig::default()).unwrap();
            assert_eq!(greedy.indices, [0, 1]);
            assert_eq!(refined.exchanges, 1);
            assert!(!refined.indices.contains(&0));
            assert!(refined.log_det > greedy.log_det);
        }

        #[test]
        fn exchange_is_monotone_and_ends_at_a_one_swap_optimum() {
            let mut rng = Rng::new(53);
            for criterion in [Optimality::DOptimal, Optimality::AOptimal] {
                for _ in 0..10 {
                    let matrix = with_features(
                        (0..14)
                            .map(|_| (0..4).map(|_| rng.normal()).collect())
                            .collect(),
                    );
                    let design = Design::new(
                        &matrix,
                        CoresetConfig {
                            criterion,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let objective =
                        |s: &[usize]| design.information(s).unwrap().objective(criterion).unwrap();
                    let mut ids = design.greedy(5).unwrap();
                    let old = objective(&ids);
                    design.refine(&mut ids).unwrap();
                    let new = objective(&ids);
                    assert!(new >= old);
                    for i in 0..ids.len() {
                        for j in 0..14 {
                            if !ids.contains(&j) {
                                let mut swapped = ids.clone();
                                swapped[i] = j;
                                assert!(objective(&swapped) <= new + 1e-10);
                            }
                        }
                    }
                }
            }
        }

        #[test]
        fn importance_fit_reconstructs_unevenly_repeated_columns() {
            let matrix = BenchmarkResponseMatrix {
                scores: vec![
                    vec![1., 1., 1., 0.],
                    vec![0., 0., 0., 1.],
                    vec![1., 1., 1., 1.],
                ],
                design: None,
            };
            let result = select_coreset(&matrix, 2, CoresetConfig::default()).unwrap();
            assert!(result.metrics.score_rmse < 1e-9);
            assert_eq!(result.metrics.kendall_tau, 1.);
            for (&j, &w) in result.indices.iter().zip(&result.weights) {
                close(w, if j == 3 { 0.25 } else { 0.75 });
            }
        }

        // Each ability threshold has repeated binary items. For n models,
        // k distinct thresholds can separate at most k adjacent pairs, hence
        // at least n-1-k ties. This bound holds for *all* weights. With
        // isolated missing thresholds there are exactly n-1-k tied pairs.
        fn threshold_suite(n: usize, m: usize) -> BenchmarkResponseMatrix {
            BenchmarkResponseMatrix {
                scores: (0..n)
                    .map(|i| (0..m).map(|j| f64::from(i > j % (n - 1))).collect())
                    .collect(),
                design: None,
            }
        }

        // Draw subsets uniformly without replacement, then give each one
        // exactly the same ridge NNLS fit as the optimized subset.
        fn random_tau(design: &Design<'_>, k: usize) -> f64 {
            let mut rng = Rng::new(214);
            let mut ids: Vec<_> = (0..design.factors.len()).collect();
            let mut total = 0.;
            for _ in 0..256 {
                for i in 0..k {
                    let j = i + rng.index(ids.len() - i);
                    ids.swap(i, j);
                }
                let (_, scores) = design.fit(&ids[..k]).unwrap();
                total += kendall_tau_b(&design.full, &scores).unwrap();
            }
            total / 256.
        }

        #[test]
        fn certified_minimal_k_at_point_98_beats_uniform_on_binary_suites() {
            for (n, m, k) in [(7, 80, 6), (12, 110, 9), (16, 120, 11)] {
                let matrix = threshold_suite(n, m);
                let config = CoresetConfig {
                    top_k: 3,
                    ..Default::default()
                };
                let result = find_minimal_coreset(&matrix, 0.98, config).unwrap();
                let pairs = (n * (n - 1) / 2) as f64;
                let bound = |size| (1. - (n - 1 - size) as f64 / pairs).sqrt();
                let uniform = random_tau(&Design::new(&matrix, config).unwrap(), k);
                eprintln!("models={n} prompts={m} K={} tau={:.9} smaller_upper={:.9} uniform={uniform:.9}",
                    result.indices.len(),result.metrics.kendall_tau,bound(k-1));
                assert!(bound(k - 1) < 0.98);
                assert_eq!(result.indices.len(), k);
                assert!(result.metrics.kendall_tau >= 0.98);
                close(result.metrics.kendall_tau, bound(k));
                assert!(result.metrics.kendall_tau > uniform + 0.03);
                assert_eq!(
                    find_minimal_coreset(
                        &matrix,
                        0.98,
                        CoresetConfig {
                            max_prompts: Some(k - 1),
                            ..config
                        }
                    ),
                    Err(Error::Unattainable)
                );
            }
        }

        #[test]
        fn two_complementary_domains_preserve_a_continuous_score_ranking() {
            let mut rng = Rng::new(872);
            let mut scores = vec![vec![]; 12];
            // Within a pair, opposite domain effects cancel in the full
            // mean. The first pair spans both calibrated feature directions.
            for pair in 0..45 {
                for (i, row) in scores.iter_mut().enumerate() {
                    let ability = 0.25 + 0.04 * i as f64;
                    let offset = if pair == 0 {
                        if i % 2 == 0 {
                            0.1
                        } else {
                            -0.1
                        }
                    } else {
                        0.4 * (rng.uniform() - 0.5)
                    };
                    row.extend([ability + offset, ability - offset]);
                }
            }
            let mut features = diagonal(2, 1.);
            features.extend((0..88).map(|_| vec![0.5 * rng.uniform(), 0.5 * rng.uniform()]));
            let matrix = BenchmarkResponseMatrix {
                scores,
                design: Some(PromptDesign::Features(features)),
            };
            let cfg = CoresetConfig::default();
            let design = Design::new(&matrix, cfg).unwrap();
            let best_single = (0..90)
                .map(|j| design.selection(vec![j], 0).unwrap().metrics.kendall_tau)
                .fold(-1., f64::max);
            let result = find_minimal_coreset(&matrix, 0.98, cfg).unwrap();
            let uniform = random_tau(&design, 2);
            eprintln!("continuous models=12 prompts=90 K={} tau={:.9} best_single={best_single:.9} uniform={uniform:.9}",
                result.indices.len(),result.metrics.kendall_tau);
            assert!(best_single < 0.98);
            assert_eq!(result.indices, [0, 1]);
            assert_eq!(result.metrics.kendall_tau, 1.);
            assert!(result.metrics.score_rmse < 1e-9);
            assert!(uniform < 0.9);
        }

        #[test]
        fn fallback_checks_non_greedy_subsets_before_increasing_size() {
            let matrix = BenchmarkResponseMatrix {
                scores: vec![vec![0.1, 0.], vec![0., 0.5], vec![0., 1.]],
                design: Some(PromptDesign::Features(vec![vec![20.], vec![1.]])),
            };
            let config = CoresetConfig::default();
            let greedy = select_coreset(&matrix, 1, config).unwrap();
            assert!(greedy.metrics.kendall_tau < 0.);
            let exact = find_minimal_coreset(&matrix, 1., config).unwrap();
            assert_eq!(exact.indices, [1]);
            assert_eq!(exact.metrics.kendall_tau, 1.);
        }

        #[test]
        fn branch_and_bound_matches_exhaustive_search_with_ties() {
            let mut rng = Rng::new(318);
            for _ in 0..16 {
                let matrix = BenchmarkResponseMatrix {
                    scores: (0..6)
                        .map(|_| (0..6).map(|_| rng.index(3) as f64).collect())
                        .collect(),
                    design: None,
                };
                let cfg = CoresetConfig::default();
                let design = Design::new(&matrix, cfg).unwrap();
                let mut best = 6;
                for mask in 1..64 {
                    let ids: Vec<_> = (0..6).filter(|i| mask & (1 << i) != 0).collect();
                    let (_, scores) = design.fit(&ids).unwrap();
                    if kendall_tau_b(&design.full, &scores).unwrap() >= 0.98 {
                        best = best.min(ids.len());
                    }
                }
                let result = find_minimal_coreset(&matrix, 0.98, cfg).unwrap();
                assert_eq!(result.indices.len(), best);
                assert!(result.metrics.kendall_tau >= 0.98);
            }
        }

        #[test]
        fn full_suite_preserves_ties_and_constant_columns() {
            let matrix = BenchmarkResponseMatrix {
                scores: vec![vec![0., 1.], vec![1., 0.], vec![1., 1.]],
                design: None,
            };
            let result = find_minimal_coreset(&matrix, 1., CoresetConfig::default()).unwrap();
            assert_eq!(result.weights, vec![0.5, 0.5]);
            assert_eq!(result.metrics.score_rmse, 0.);
            let constant = BenchmarkResponseMatrix {
                scores: vec![vec![0.; 10]; 4],
                design: None,
            };
            let result = find_minimal_coreset(&constant, 1., CoresetConfig::default()).unwrap();
            assert_eq!(result.indices, [0]);
            assert_eq!(result.metrics.kendall_tau, 1.);
        }

        #[test]
        fn benchmark_and_design_json_round_trip() {
            let matrix = with_features(vec![vec![1., 0.5], vec![0., 1.]]);
            let json = serde_json::to_string(&matrix).unwrap();
            assert_eq!(
                serde_json::from_str::<BenchmarkResponseMatrix>(&json).unwrap(),
                matrix
            );
            let selection = select_coreset(&matrix, 2, CoresetConfig::default()).unwrap();
            let json = serde_json::to_string(&selection).unwrap();
            let copy: CoresetSelection = serde_json::from_str(&json).unwrap();
            assert_eq!(copy.metrics, selection.metrics);
            assert_eq!(copy.indices, selection.indices);
            assert_eq!(copy.weights, selection.weights);
            close(copy.log_det, selection.log_det);
        }

        #[test]
        fn rejects_misaligned_design_and_malformed_score_matrices() {
            for scores in [
                vec![],
                vec![vec![1.]],
                vec![vec![], vec![]],
                vec![vec![0.], vec![0., 1.]],
                vec![vec![0.], vec![f64::NAN]],
            ] {
                let matrix = BenchmarkResponseMatrix {
                    scores,
                    design: None,
                };
                assert!(select_coreset(&matrix, 1, CoresetConfig::default()).is_err());
            }
            let mut matrix = threshold_suite(3, 2);
            for design in [
                PromptDesign::Features(vec![vec![1.]]),
                PromptDesign::Features(vec![vec![0.], vec![0., 1.]]),
                PromptDesign::Irt {
                    discriminations: vec![vec![1.]; 2],
                    intercepts: vec![0.; 2],
                    abilities: vec![vec![1.]; 2],
                },
                PromptDesign::Irt {
                    discriminations: vec![vec![0.]; 2],
                    intercepts: vec![0.; 2],
                    abilities: vec![vec![1.]; 3],
                },
            ] {
                matrix.design = Some(design);
                assert!(matrix.prompt_fisher_information(0).is_err());
            }
        }

        #[test]
        fn rejects_invalid_budget_ridges_and_tau() {
            let matrix = threshold_suite(4, 3);
            let cfg = CoresetConfig::default();
            assert_eq!(select_coreset(&matrix, 0, cfg), Err(Error::InvalidSize));
            assert_eq!(select_coreset(&matrix, 4, cfg), Err(Error::InvalidSize));
            assert_eq!(matrix.prompt_fisher_information(3), Err(Error::InvalidSize));
            for bad in [
                CoresetConfig { lambda: 0., ..cfg },
                CoresetConfig {
                    weight_ridge: f64::NAN,
                    ..cfg
                },
                CoresetConfig { top_k: 5, ..cfg },
                CoresetConfig {
                    max_prompts: Some(0),
                    ..cfg
                },
            ] {
                assert_eq!(select_coreset(&matrix, 1, bad), Err(Error::InvalidConfig));
            }
            for bad in [-1.1, 1.1, f64::NAN] {
                assert_eq!(
                    find_minimal_coreset(&matrix, bad, cfg),
                    Err(Error::InvalidConfig)
                );
            }
        }
    }
}
