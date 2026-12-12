// SPDX-License-Identifier: Apache-2.0
//! Empirical games, evolutionary rankings and agent diversity.
//!
//! Agent and action indices are zero-based. Matrices are row-major. In a
//! symmetric game the column player's matrix is the transpose of the row
//! player's, so the row matrix itself need not be symmetric. Payoffs are
//! utilities to maximize. Entropies and log determinants use natural logs.
//!
//! The evolutionary ranking, equilibrium distribution and spectral diversity
//! answer different questions. For example, each agent in this cycle gets
//! one third of the equilibrium mass, but its payoff rows span two dimensions.
//!
//! ```
//! use upp_core::egta_alpharank::*;
//!
//! let game = vec![vec![0., 1., -1.], vec![-1., 0., 1.], vec![1., -1., 0.]];
//! let cfg = AlphaRankConfig { population_size: 20, alpha: 1., epsilon: 0. };
//! let sweep = alpha_sweep(&[0., 1., 1000.], |alpha| {
//!     single_population_alpha_rank(&game, AlphaRankConfig { alpha, ..cfg })
//! })?;
//! assert!(sweep.steps.iter().all(|s| s.mass_outside_mccs == 0.));
//! let equilibrium = nash_averaging(&game)?;
//! assert!((equilibrium.strategy[0] - 1. / 3.).abs() < 1e-12);
//! assert!((vendi_score(&cosine_kernel(&game)?, 1.)? - 2.).abs() < 1e-12);
//! # Ok::<(), Error>(())
//! ```

use std::fmt;

pub type Matrix = Vec<Vec<f64>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidSize,
    InvalidConfig,
    InvalidPayoff,
    InvalidStrategy,
    InvalidTransition,
    InvalidKernel,
    InvalidTree,
    NumericalLimit,
    NoConvergence,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSize => "empty input, invalid index or mismatched dimensions",
            Self::InvalidConfig => "invalid game or solver parameter",
            Self::InvalidPayoff => "invalid or nonfinite payoff",
            Self::InvalidStrategy => "expected a probability distribution",
            Self::InvalidTransition => "expected a row-stochastic transition matrix",
            Self::InvalidKernel => "expected a symmetric positive semidefinite kernel",
            Self::InvalidTree => "invalid game tree or information set",
            Self::NumericalLimit => "calculation exceeded floating-point precision or range",
            Self::NoConvergence => "solver failed to reach the required accuracy",
        })
    }
}
impl std::error::Error for Error {}

fn shape(a: &[Vec<f64>]) -> Result<(usize, usize), Error> {
    let cols = a.first().ok_or(Error::InvalidSize)?.len();
    if cols == 0 || a.iter().any(|r| r.len() != cols) {
        return Err(Error::InvalidSize);
    }
    if !a.iter().flatten().all(|v| v.is_finite()) {
        return Err(Error::InvalidPayoff);
    }
    Ok((a.len(), cols))
}

fn square(a: &[Vec<f64>]) -> Result<usize, Error> {
    let (n, m) = shape(a)?;
    if n != m {
        return Err(Error::InvalidSize);
    }
    Ok(n)
}

fn bimatrix(a: &[Vec<f64>], b: &[Vec<f64>]) -> Result<(usize, usize), Error> {
    let dims = shape(a)?;
    if dims != shape(b)? {
        return Err(Error::InvalidSize);
    }
    Ok(dims)
}

fn dot(x: &[f64], y: &[f64]) -> f64 {
    debug_assert_eq!(x.len(), y.len());
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}

fn simplex(x: &[f64], n: usize) -> Result<(), Error> {
    if x.len() != n {
        return Err(Error::InvalidSize);
    }
    if x.iter().any(|v| !(0.0..=1.0).contains(v)) || (x.iter().sum::<f64>() - 1.).abs() > 1e-12 {
        return Err(Error::InvalidStrategy);
    }
    Ok(())
}

fn normalize(x: &mut [f64]) -> Result<(), Error> {
    let total = x.iter().sum::<f64>();
    if total <= 0. || !total.is_finite() || x.iter().any(|&v| v < 0.) {
        return Err(Error::NumericalLimit);
    }
    for v in x {
        *v /= total;
    }
    Ok(())
}

/// Parameters for finite-population α-Rank (Omidshafiei et al., 2019).
/// With probability `epsilon`, replace fixation by an unconditional switch
/// to a uniformly chosen neighbor. Zero gives the unperturbed Moran chain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlphaRankConfig {
    pub population_size: usize,
    pub alpha: f64,
    pub epsilon: f64,
}

impl AlphaRankConfig {
    fn validate(self) -> Result<(), Error> {
        if self.population_size < 2
            || !self.alpha.is_finite()
            || self.alpha < 0.
            || !(0.0..=1.0).contains(&self.epsilon)
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

/// Fixation of one mutant in a single population, excluding self-play
/// from each individual's expected payoff. The two indices must differ.
pub fn moran_fixation(
    payoff: &[Vec<f64>],
    resident: usize,
    mutant: usize,
    population_size: usize,
    alpha: f64,
) -> Result<f64, Error> {
    let n = square(payoff)?;
    if resident >= n || mutant >= n || resident == mutant {
        return Err(Error::InvalidSize);
    }
    let cfg = AlphaRankConfig {
        population_size,
        alpha,
        epsilon: 0.,
    };
    cfg.validate()?;
    if alpha == 0. {
        return Ok(1. / population_size as f64);
    }
    Ok(moran_pair(payoff, resident, mutant, cfg)?.probability)
}

struct Fixation {
    probability: f64,
    log_probability: f64,
    limit: f64,
}

// Compute both finite and infinite selection. The payoff difference d(l)
// is affine in l. Its kth prefix sum is k*d((k+1)/2). Use the closed
// form to avoid accumulating error across sign changes. The maximum
// prefix *mean* occurs at an endpoint, so only those two means can
// tie with k=0 under infinite selection unless every difference is zero.
fn moran_pair(a: &[Vec<f64>], i: usize, j: usize, cfg: AlphaRankConfig) -> Result<Fixation, Error> {
    let m = cfg.population_size;
    let neutral = 1. / m as f64;
    let cross = a[i][j] - a[j][i];
    let left = a[i][i] - a[j][i];
    let right = a[i][j] - a[j][j];
    let d1 = cross + (m - 2) as f64 * left;
    let dn = cross + (m - 2) as f64 * right;
    if !d1.is_finite() || !dn.is_finite() {
        return Err(Error::NumericalLimit);
    }
    let mean = 0.5 * d1 + 0.5 * dn;
    let limit = if d1.max(mean) > 0. {
        0.
    } else if d1 == 0. && dn == 0. {
        neutral
    } else if d1 == 0. || mean == 0. {
        0.5
    } else {
        1.
    };
    if cfg.alpha == 0. || (d1 == 0. && dn == 0.) {
        return Ok(Fixation {
            probability: neutral,
            log_probability: neutral.ln(),
            limit,
        });
    }

    let (mut peak, mut scaled) = (0_f64, 1.);
    for k in 1..m {
        let half = (k - 1) as f64 / 2.;
        let d = (cross + ((m - 2) as f64 - half) * left + half * right) / (m - 1) as f64;
        if !d.is_finite() {
            return Err(Error::NumericalLimit);
        }
        let term = cfg.alpha * d * k as f64;
        if term == f64::INFINITY {
            return Ok(Fixation {
                probability: 0.,
                log_probability: f64::NEG_INFINITY,
                limit,
            });
        }
        if term > peak {
            scaled = 1. + scaled * (peak - term).exp();
            peak = term;
        } else {
            scaled += (term - peak).exp();
        }
    }
    Ok(Fixation {
        probability: (-peak).exp() / scaled,
        log_probability: -peak - scaled.ln(),
        limit,
    })
}

/// Constant mutant payoff advantage in one population of a profile game.
/// Evaluate the unfavorable branch as a decaying exponential times the
/// favorable branch. `expm1` preserves the neutral limit for small gaps.
pub fn fermi_fixation(delta: f64, population_size: usize, alpha: f64) -> Result<f64, Error> {
    AlphaRankConfig {
        population_size,
        alpha,
        epsilon: 0.,
    }
    .validate()?;
    Ok(fermi_pair(delta, population_size, alpha)?.probability)
}

fn fermi_pair(delta: f64, population_size: usize, alpha: f64) -> Result<Fixation, Error> {
    if !delta.is_finite() {
        return Err(Error::InvalidPayoff);
    }
    let z = alpha * delta.abs();
    let neutral = 1. / population_size as f64;
    let favorable = if z == 0. {
        neutral
    } else {
        (-z).exp_m1() / (-z * population_size as f64).exp_m1()
    };
    let penalty = if delta < 0. {
        z * (population_size - 1) as f64
    } else {
        0.
    };
    Ok(Fixation {
        probability: favorable * (-penalty).exp(),
        log_probability: favorable.ln() - penalty,
        limit: if delta == 0. {
            neutral
        } else if delta > 0. {
            1.
        } else {
            0.
        },
    })
}

/// Sink strongly connected components of a nonnegative weighted graph.
/// An arc exists exactly when its weight is positive. Both levels of
/// indices are sorted. Tarjan's algorithm uses explicit DFS frames.
pub fn sink_sccs(graph: &[Vec<f64>]) -> Result<Vec<Vec<usize>>, Error> {
    let n = square(graph)?;
    if graph.iter().flatten().any(|&v| v < 0.) {
        return Err(Error::InvalidTransition);
    }
    let mut index = vec![n; n];
    let mut low = vec![n; n];
    let mut active = Vec::new();
    let mut component = vec![n; n];
    let mut sinks = Vec::new();
    let mut next = 0;
    for start in 0..n {
        if index[start] < n {
            continue;
        }
        let mut dfs = vec![(start, 0)];
        while let Some(&mut (v, ref mut edge)) = dfs.last_mut() {
            if index[v] == n {
                index[v] = next;
                low[v] = next;
                next += 1;
                active.push(v);
            }
            if *edge < n {
                let w = *edge;
                *edge += 1;
                if graph[v][w] > 0. {
                    if index[w] == n {
                        dfs.push((w, 0));
                    } else if component[w] == n {
                        low[v] = low[v].min(index[w]);
                    }
                }
                continue;
            }

            dfs.pop();
            if let Some(&(parent, _)) = dfs.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                let mut class = Vec::new();
                while let Some(w) = active.pop() {
                    class.push(w);
                    component[w] = v;
                    if w == v {
                        break;
                    }
                }
                if class.iter().all(|&i| {
                    graph[i]
                        .iter()
                        .enumerate()
                        .all(|(j, &p)| p == 0. || component[j] == v)
                }) {
                    class.sort_unstable();
                    sinks.push(class);
                }
            }
        }
    }
    sinks.sort_unstable();
    Ok(sinks)
}

// Partial pivoting. Caller scales the equations and chooses the smallest
// reliable pivot. A singular or badly conditioned system is reported.
fn solve_linear(mut a: Matrix, mut b: Vec<f64>, min_pivot: f64) -> Option<Vec<f64>> {
    let n = b.len();
    for k in 0..n {
        let pivot = (k..n).max_by(|&i, &j| a[i][k].abs().total_cmp(&a[j][k].abs()))?;
        if a[pivot][k].abs() <= min_pivot {
            return None;
        }
        a.swap(pivot, k);
        b.swap(pivot, k);
        let (top, bottom) = a.split_at_mut(k + 1);
        for (i, row) in bottom.iter_mut().enumerate() {
            let ratio = row[k] / top[k][k];
            for j in k + 1..n {
                row[j] -= ratio * top[k][j];
            }
            b[i + k + 1] -= ratio * b[k];
        }
    }
    for i in (0..n).rev() {
        b[i] = (b[i] - dot(&a[i][i + 1..], &b[i + 1..])) / a[i][i];
    }
    b.iter().all(|v| v.is_finite()).then_some(b)
}

fn residual(p: &[Vec<f64>], x: &[f64]) -> f64 {
    x.iter()
        .enumerate()
        .map(|(j, &v)| {
            (p.iter()
                .zip(x)
                .map(|(row, mass)| row[j] * mass)
                .sum::<f64>()
                - v)
                .abs()
        })
        .sum()
}

// Solve a recurrent class. Form 1-Pii from the exit probabilities so
// that even switches far below machine epsilon remain distinguishable.
fn stationary_class(mut p: Matrix) -> Result<Vec<f64>, Error> {
    let n = p.len();
    let mut a = vec![vec![1.; n]; n];
    let mut b = vec![0.; n];
    b[n - 1] = 1.;
    for (i, row) in p.iter_mut().enumerate() {
        row[i] = 0.;
        let exit = row.iter().sum::<f64>();
        for (j, equation) in a[..n - 1].iter_mut().enumerate() {
            equation[i] = if i == j { -exit } else { row[j] };
        }
    }
    if let Some(mut x) = solve_linear(a, b, 1e-6) {
        if x.iter().all(|&v| v >= 0.) {
            normalize(&mut x)?;
            return Ok(x);
        }
    }

    log_stationary(p, &[])
}

fn log_add(x: f64, y: f64) -> f64 {
    let peak = x.max(y);
    if peak == f64::NEG_INFINITY {
        peak
    } else {
        peak + (x.min(y) - peak).exp().ln_1p()
    }
}

// Grassmann–Taksar–Heyman elimination conditions on the next exit, avoiding
// subtraction of nearly equal probabilities. Work in log rates to preserve
// paths even if a product of transition probabilities would underflow.
fn log_stationary(mut p: Matrix, rare: &[(usize, usize, f64)]) -> Result<Vec<f64>, Error> {
    let n = p.len();
    for (i, row) in p.iter_mut().enumerate() {
        row[i] = 0.;
    }
    // Rescaling all rates by one factor leaves flow balance unchanged.
    let peak = p
        .iter()
        .flatten()
        .copied()
        .fold(0., f64::max)
        .max(f64::MIN_POSITIVE);
    for v in p.iter_mut().flatten() {
        *v = (*v / peak).ln();
    }
    for &(i, j, log_p) in rare {
        p[i][j] = log_p - peak.ln();
    }
    let mut exits = vec![0.; n];
    for k in (1..n).rev() {
        let (rows, rest) = p.split_at_mut(k);
        let rate = rest[0][..k]
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, log_add);
        if !rate.is_finite() {
            return Err(Error::NumericalLimit);
        }
        exits[k] = rate;
        for (i, row) in rows.iter_mut().enumerate() {
            for j in 0..k {
                if i != j {
                    row[j] = log_add(row[j], row[k] + (rest[0][j] - rate));
                }
            }
        }
    }
    let mut x = vec![0.; n];
    for j in 1..n {
        let flow = (0..j)
            .map(|i| x[i] + p[i][j])
            .fold(f64::NEG_INFINITY, log_add);
        x[j] = flow - exits[j];
    }
    let max = x.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    for v in &mut x {
        *v = (*v - max).exp();
    }
    normalize(&mut x)?;
    Ok(x)
}

/// Solve πP = π with unit mass, verifying the L1 residual below 1e-11.
/// For a reducible chain use the Cesàro limit from a uniform start.
/// Transient states are eliminated by conditioning on their next exit.
pub fn stationary_distribution(p: &[Vec<f64>]) -> Result<Vec<f64>, Error> {
    let n = square(p)?;
    for row in p {
        simplex(row, n).map_err(|_| Error::InvalidTransition)?;
    }
    let classes = sink_sccs(p)?;
    let mut initial = vec![1. / n as f64; n];
    if classes.len() > 1 {
        let mut transient = vec![true; n];
        for &i in classes.iter().flatten() {
            transient[i] = false;
        }
        let mut rates = p.to_vec();
        for (k, &remove) in transient.iter().enumerate() {
            if !remove {
                continue;
            }
            let mut out = std::mem::take(&mut rates[k]);
            out[k] = 0.;
            normalize(&mut out)?;
            for (j, &prob) in out.iter().enumerate() {
                initial[j] += initial[k] * prob;
            }
            initial[k] = 0.;
            for (i, row) in rates.iter_mut().enumerate().filter(|(_, r)| !r.is_empty()) {
                let incoming = std::mem::take(&mut row[k]);
                for (j, &prob) in out.iter().enumerate() {
                    if i != j {
                        row[j] += incoming * prob;
                    }
                }
            }
        }
    }
    let mut x = vec![0.; n];
    for class in classes {
        let mass = class.iter().map(|&i| initial[i]).sum::<f64>();
        let sub = class
            .iter()
            .map(|&i| class.iter().map(|&j| p[i][j]).collect())
            .collect();
        for (&i, v) in class.iter().zip(stationary_class(sub)?) {
            x[i] = mass * v;
        }
    }
    normalize(&mut x)?;
    simplex(&x, n)?;
    if residual(p, &x) >= 1e-11 {
        return Err(Error::NoConvergence);
    }
    Ok(x)
}

/// The ranking at finite selection and sink components of the unperturbed
/// α → ∞ chain. Positive finite-α reverse transitions can connect all states,
/// even when there are several distinct limiting response components.
#[derive(Debug, Clone, PartialEq)]
pub struct AlphaRank {
    /// Representable transition probabilities. At extreme selection, tiny
    /// rates may round to zero even though their log ratios still affect π.
    pub transition: Matrix,
    pub stationary: Vec<f64>,
    pub residual_l1: f64,
    pub sink_mccs: Vec<Vec<usize>>,
    /// Available when the unperturbed limiting chain has one closed class.
    pub limiting_stationary: Option<Vec<f64>>,
}

struct MutationChain {
    finite: Matrix,
    limit: Matrix,
    rare: Vec<(usize, usize, f64)>,
    config: AlphaRankConfig,
    neighbors: usize,
}

impl MutationChain {
    fn new(n: usize, neighbors: usize, config: AlphaRankConfig) -> Result<Self, Error> {
        config.validate()?;
        let finite = vec![vec![0.; n]; n];
        Ok(Self {
            limit: finite.clone(),
            finite,
            rare: Vec::new(),
            neighbors,
            config,
        })
    }

    fn edge(&mut self, i: usize, j: usize, rho: Fixation) {
        let eps = self.config.epsilon;
        let count = self.neighbors as f64;
        self.finite[i][j] = ((1. - eps) * rho.probability + eps) / count;
        self.limit[i][j] = rho.limit / count;
        if self.finite[i][j] < f64::MIN_POSITIVE {
            let log_p = log_add((-eps).ln_1p() + rho.log_probability, eps.ln()) - count.ln();
            if log_p.is_finite() {
                self.rare.push((i, j, log_p));
            }
        }
    }

    fn solve(mut self) -> Result<AlphaRank, Error> {
        for p in [&mut self.finite, &mut self.limit] {
            for (i, row) in p.iter_mut().enumerate() {
                let out = row.iter().sum::<f64>();
                if out > 1. {
                    normalize(row)?;
                } else {
                    row[i] = 1. - out;
                }
            }
        }
        // Even when every switch between basins rounds to zero, the
        // relative rates determine their stationary masses at finite α.
        let sink_mccs = sink_sccs(&self.limit)?;
        let stationary = if !self.rare.is_empty() && sink_mccs.len() > 1 {
            log_stationary(self.finite.clone(), &self.rare)?
        } else {
            stationary_distribution(&self.finite)?
        };
        let residual_l1 = residual(&self.finite, &stationary);
        if residual_l1 >= 1e-11 {
            return Err(Error::NoConvergence);
        }
        // With multiple closed classes the limit matrix alone cannot
        // determine the relative masses selected by rare reverse mutations.
        let limiting_stationary = (sink_mccs.len() == 1)
            .then(|| stationary_distribution(&self.limit))
            .transpose()?;
        Ok(AlphaRank {
            residual_l1,
            transition: self.finite,
            stationary,
            sink_mccs,
            limiting_stationary,
        })
    }
}

/// Single-population α-Rank for a symmetric game with row payoffs `payoff`.
pub fn single_population_alpha_rank(
    payoff: &[Vec<f64>],
    config: AlphaRankConfig,
) -> Result<AlphaRank, Error> {
    let n = square(payoff)?;
    let mut chain = MutationChain::new(n, n - 1, config)?;
    for i in 0..n {
        for j in 0..n {
            if i != j {
                chain.edge(i, j, moran_pair(payoff, i, j, config)?);
            }
        }
    }
    chain.solve()
}

/// Multi-population α-Rank. `payoffs[profile][player]` gives every player's
/// utility at a joint action. Profiles use mixed-radix order with the last
/// player's action varying fastest. Only unilateral mutations are allowed,
/// each proposed with probability 1 / Σₚ (actions[p] − 1).
pub fn multi_population_alpha_rank(
    actions: &[usize],
    payoffs: &[Vec<f64>],
    config: AlphaRankConfig,
) -> Result<AlphaRank, Error> {
    let (n, players) = shape(payoffs)?;
    if actions.len() != players
        || actions.contains(&0)
        || actions.iter().copied().try_fold(1usize, usize::checked_mul) != Some(n)
    {
        return Err(Error::InvalidSize);
    }
    let mut chain = MutationChain::new(n, actions.iter().map(|count| count - 1).sum(), config)?;
    let mut stride = 1;
    for (p, &count) in actions.iter().enumerate().rev() {
        for i in 0..n {
            let base = i - (i / stride % count) * stride;
            for action in 0..count {
                let j = base + action * stride;
                if i == j {
                    continue;
                }
                let delta = payoffs[j][p] - payoffs[i][p];
                chain.edge(
                    i,
                    j,
                    fermi_pair(delta, config.population_size, config.alpha)?,
                );
            }
        }
        stride *= count;
    }
    chain.solve()
}

/// Bimatrix convenience wrapper. State (i, j) has index i * columns + j.
pub fn bimatrix_alpha_rank(
    a: &[Vec<f64>],
    b: &[Vec<f64>],
    config: AlphaRankConfig,
) -> Result<AlphaRank, Error> {
    let (rows, cols) = bimatrix(a, b)?;
    let payoffs: Matrix = a
        .iter()
        .flatten()
        .zip(b.iter().flatten())
        .map(|(&x, &y)| vec![x, y])
        .collect();
    multi_population_alpha_rank(&[rows, cols], &payoffs, config)
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlphaStep {
    pub alpha: f64,
    pub stationary: Vec<f64>,
    pub residual_l1: f64,
    /// Total variation from the previous point, zero at the first point.
    pub change: f64,
    pub mass_outside_mccs: f64,
    /// Total variation to the unperturbed limiting distribution, if unique.
    pub distance_to_limit: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlphaSweep {
    pub steps: Vec<AlphaStep>,
    /// End index of the largest observed change, if any. This diagnostic
    /// depends on grid spacing and does not imply a discontinuity.
    pub largest_shift: Option<usize>,
}

fn total_variation(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).map(|(a, b)| (a - b).abs()).sum::<f64>() / 2.
}

/// Evaluate a strictly increasing schedule. Supply either ranking function
/// via a closure to keep the game, population and perturbation fixed.
pub fn alpha_sweep(
    schedule: &[f64],
    mut rank: impl FnMut(f64) -> Result<AlphaRank, Error>,
) -> Result<AlphaSweep, Error> {
    if schedule.is_empty()
        || schedule.iter().any(|&v| v < 0. || !v.is_finite())
        || schedule.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(Error::InvalidConfig);
    }
    let mut steps: Vec<AlphaStep> = Vec::new();
    let mut largest_shift = None;
    let mut max_change = 0.;
    for &alpha in schedule {
        let result = rank(alpha)?;
        let stationary = result.stationary;
        let mut outside = stationary.clone();
        for &i in result.sink_mccs.iter().flatten() {
            *outside.get_mut(i).ok_or(Error::InvalidSize)? = 0.;
        }
        let change = if let Some(last) = steps.last() {
            if last.stationary.len() != stationary.len() {
                return Err(Error::InvalidSize);
            }
            total_variation(&last.stationary, &stationary)
        } else {
            0.
        };
        if change > max_change {
            max_change = change;
            largest_shift = Some(steps.len());
        }
        steps.push(AlphaStep {
            alpha,
            residual_l1: result.residual_l1,
            change,
            mass_outside_mccs: outside.iter().sum(),
            distance_to_limit: result
                .limiting_stationary
                .as_ref()
                .map(|x| total_variation(x, &stationary)),
            stationary,
        });
    }
    Ok(AlphaSweep {
        steps,
        largest_shift,
    })
}

/// Expected utilities and unilateral improvements, in the original payoff units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NashGap {
    pub row_value: f64,
    pub col_value: f64,
    pub row_gain: f64,
    pub col_gain: f64,
    /// Sum of both gains. In a zero-sum game exploitability is half this sum.
    pub nash_conv: f64,
}

impl NashGap {
    /// Mean unilateral gain, the exploitability convention for two-player
    /// zero-sum games. In general-sum games use the individual gains.
    pub fn exploitability(&self) -> f64 {
        self.nash_conv / 2.
    }
}

/// Evaluate both pure best responses exactly by enumeration. Both matrices
/// index the row action first, including the column player's payoffs.
pub fn verify_nash_equilibrium(
    payoff_a: &[Vec<f64>],
    payoff_b: &[Vec<f64>],
    strat_a: &[f64],
    strat_b: &[f64],
) -> Result<NashGap, Error> {
    let (m, n) = bimatrix(payoff_a, payoff_b)?;
    simplex(strat_a, m)?;
    simplex(strat_b, n)?;
    let rows: Vec<_> = payoff_a.iter().map(|r| dot(r, strat_b)).collect();
    let mut cols = vec![0.; n];
    for (r, &p) in payoff_b.iter().zip(strat_a) {
        for (c, &v) in cols.iter_mut().zip(r) {
            *c += p * v;
        }
    }
    // Sum weighted shortfalls to avoid subtracting two large expectations.
    let gain = |values: &[f64], mix: &[f64]| -> f64 {
        let best = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        values.iter().zip(mix).map(|(&v, &p)| p * (best - v)).sum()
    };
    let row_value = dot(&rows, strat_a);
    let col_value = dot(&cols, strat_b);
    let row_gain = gain(&rows, strat_a);
    let col_gain = gain(&cols, strat_b);
    let nash_conv = row_gain + col_gain;
    if !row_value.is_finite() || !col_value.is_finite() || !nash_conv.is_finite() {
        return Err(Error::NumericalLimit);
    }
    Ok(NashGap {
        row_value,
        col_value,
        row_gain,
        col_gain,
        nash_conv,
    })
}

/// A checked endpoint of a Lemke–Howson complementary path.
#[derive(Debug, Clone, PartialEq)]
pub struct BimatrixEquilibrium {
    pub row: Vec<f64>,
    pub col: Vec<f64>,
    pub gap: NashGap,
    pub dropped_label: usize,
    pub pivots: usize,
}

// P: Bᵀ x + s = 1, Q: v + A y = 1. The first m labels index (x,v),
// the last n index (s,y). The rightmost column is the right hand side.
struct Tableau {
    rows: Matrix,
    basis: Vec<usize>,
    slack_start: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PivotRule {
    Lexicographic,
    LargestZeroStep,
}

impl Tableau {
    fn new(payoffs: &[Vec<f64>], transpose: bool) -> Self {
        let (m, n) = (payoffs.len(), payoffs[0].len());
        let (size, slack_start) = if transpose { (n, m) } else { (m, 0) };
        let mut rows = vec![vec![0.; m + n + 1]; size];
        let basis: Vec<_> = (slack_start..slack_start + size).collect();
        for (r, &label) in rows.iter_mut().zip(&basis) {
            r[label] = 1.;
            r[m + n] = 1.;
        }
        // Independent positive affine maps preserve both best-response sets.
        let lo = payoffs
            .iter()
            .flatten()
            .copied()
            .fold(f64::INFINITY, f64::min);
        let hi = payoffs
            .iter()
            .flatten()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        for (i, r) in payoffs.iter().enumerate() {
            for (j, &v) in r.iter().enumerate() {
                let (k, l) = if transpose { (j, i) } else { (i, m + j) };
                rows[k][l] = if hi == lo {
                    1.
                } else if (hi - lo).is_finite() {
                    1. + (v - lo) / (hi - lo)
                } else {
                    2. + v / hi.max(-lo)
                };
            }
        }
        Self {
            rows,
            basis,
            slack_start,
        }
    }

    fn pivot(&mut self, enter: usize, rule: PivotRule) -> Result<usize, Error> {
        let rhs = self.rows[0].len() - 1;
        // The original slack columns now hold the inverse basis. Comparing
        // them after the ordinary ratio implements RHS perturbations
        // (1 + ε, 1 + ε², ...) without ever choosing a numerical ε.
        let key = |i: usize| {
            let r = &self.rows[i];
            std::iter::once(rhs)
                .chain(self.slack_start..self.slack_start + self.rows.len())
                .map(move |j| r[j] / r[enter])
        };
        // On the rescaled tableau a cancellation residual at zero must
        // neither become the pivot nor decide an otherwise tied ratio.
        const ROUND_OFF: f64 = 64. * f64::EPSILON;
        let min_pivot = match rule {
            PivotRule::Lexicographic => ROUND_OFF,
            PivotRule::LargestZeroStep => 1e-10,
        };
        let p = (0..self.rows.len())
            .filter(|&i| self.rows[i][enter] > min_pivot)
            .min_by(|&i, &j| {
                if rule == PivotRule::LargestZeroStep
                    && self.rows[i][rhs] == 0.
                    && self.rows[j][rhs] == 0.
                {
                    return self.rows[j][enter]
                        .total_cmp(&self.rows[i][enter])
                        .then_with(|| self.basis[i].cmp(&self.basis[j]));
                }
                key(i)
                    .zip(key(j))
                    .find_map(|(x, y)| {
                        ((x - y).abs() > ROUND_OFF * x.abs().max(y.abs()).max(1.))
                            .then(|| x.total_cmp(&y))
                    })
                    .unwrap_or_else(|| self.basis[i].cmp(&self.basis[j]))
            })
            .ok_or(Error::NumericalLimit)?;
        let scale = self.rows[p][enter];
        for v in &mut self.rows[p] {
            *v /= scale;
        }
        let pivot = self.rows[p].clone();
        for (i, r) in self.rows.iter_mut().enumerate() {
            if i != p {
                let c = r[enter];
                for (v, &w) in r.iter_mut().zip(&pivot) {
                    *v -= c * w;
                }
            }
            if !r.iter().all(|v| v.is_finite()) || r[rhs] < -1e-12 {
                return Err(Error::NumericalLimit);
            }
            r[rhs] = r[rhs].max(0.);
        }
        Ok(std::mem::replace(&mut self.basis[p], enter))
    }

    fn strategy(&self, start: usize, len: usize) -> Result<Vec<f64>, Error> {
        let mut mix = vec![0.; len];
        for (&label, r) in self.basis.iter().zip(&self.rows) {
            if (start..start + len).contains(&label) {
                mix[label - start] = r[r.len() - 1];
            }
        }
        normalize(&mut mix)?;
        Ok(mix)
    }
}

/// Drop one label (row actions followed by column actions) and pivot until
/// it reappears. Reject any endpoint with NashConv ≥ 1e−10 on the input game.
pub fn lemke_howson(
    a: &[Vec<f64>],
    b: &[Vec<f64>],
    dropped_label: usize,
) -> Result<BimatrixEquilibrium, Error> {
    let (m, n) = bimatrix(a, b)?;
    if dropped_label >= m + n {
        return Err(Error::InvalidSize);
    }
    let mut tables = [Tableau::new(b, true), Tableau::new(a, false)];
    let mut side = usize::from(dropped_label >= m);
    let mut enter = dropped_label;
    let mut seen = std::collections::HashSet::new();
    loop {
        // In exact arithmetic a lexicographic path cannot revisit a basis
        // pair with the same entering variable. Detect floating-point cycles.
        if !seen.insert((
            side,
            enter,
            tables[0].basis.clone(),
            tables[1].basis.clone(),
        )) {
            return Err(Error::NoConvergence);
        }
        enter = tables[side].pivot(enter, PivotRule::Lexicographic)?;
        if enter == dropped_label {
            break;
        }
        side ^= 1;
    }
    let row = tables[0].strategy(0, m)?;
    let col = tables[1].strategy(m, n)?;
    let gap = verify_nash_equilibrium(a, b, &row, &col)?;
    if gap.nash_conv >= 1e-10 {
        return Err(Error::NumericalLimit);
    }
    Ok(BimatrixEquilibrium {
        row,
        col,
        gap,
        dropped_label,
        pivots: seen.len(),
    })
}

/// Distinct endpoints across all initial labels (coordinate tolerance 1e−10).
/// Some Nash equilibria are unreachable from the artificial origin.
pub fn lemke_howson_all(a: &[Vec<f64>], b: &[Vec<f64>]) -> Result<Vec<BimatrixEquilibrium>, Error> {
    let (m, n) = bimatrix(a, b)?;
    let mut equilibria: Vec<BimatrixEquilibrium> = Vec::new();
    for label in 0..m + n {
        let eq = lemke_howson(a, b, label)?;
        let duplicate = equilibria.iter().any(|e| {
            e.row
                .iter()
                .chain(&e.col)
                .zip(eq.row.iter().chain(&eq.col))
                .all(|(p, q)| (p - q).abs() <= 1e-10)
        });
        if !duplicate {
            equilibria.push(eq);
        }
    }
    Ok(equilibria)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicatorMethod {
    /// Fourth-order Runge–Kutta on logarithmic weights.
    Rk4,
    /// Discrete update proportional to xᵢ exp(step · (Mx)ᵢ).
    MultiplicativeWeights,
}

/// Replicator trajectory, including the initial distribution. Writing
/// x = softmax(z) gives xᵢ' = xᵢ ((Mx)ᵢ − xᵀMx) for z' = Mx. Subtracting
/// a common fitness from z' leaves the dynamics and exact zeros unchanged.
pub fn replicator_dynamics(
    payoff: &[Vec<f64>],
    initial: &[f64],
    method: ReplicatorMethod,
    step: f64,
    steps: usize,
) -> Result<Matrix, Error> {
    let n = square(payoff)?;
    simplex(initial, n)?;
    if !step.is_finite() || step <= 0. {
        return Err(Error::InvalidConfig);
    }
    let mut path = vec![initial.to_vec()];
    path.try_reserve_exact(steps)
        .map_err(|_| Error::InvalidSize)?;
    let mut logs: Vec<_> = initial.iter().map(|p| p.ln()).collect();
    let fitness = |x: &[f64]| {
        let mut values: Vec<_> = payoff.iter().map(|r| dot(r, x)).collect();
        let best = values
            .iter()
            .zip(initial)
            .filter_map(|(&v, &p)| (p > 0.).then_some(v))
            .fold(f64::NEG_INFINITY, f64::max);
        for (v, &p) in values.iter_mut().zip(initial) {
            *v = if p > 0. { *v - best } else { 0. };
        }
        values
    };
    let probabilities = |z: &[f64]| {
        let max = z.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut x: Vec<_> = z.iter().map(|v| (v - max).exp()).collect();
        normalize(&mut x)?;
        Ok::<_, Error>(x)
    };
    for t in 0..steps {
        let advance = |k: &[f64], h: f64| -> Vec<_> {
            logs.iter().zip(k).map(|(&v, &d)| v + h * d).collect()
        };
        let k1 = fitness(&path[t]);
        let slope = match method {
            ReplicatorMethod::MultiplicativeWeights => k1,
            ReplicatorMethod::Rk4 => {
                let k2 = fitness(&probabilities(&advance(&k1, step / 2.))?);
                let k3 = fitness(&probabilities(&advance(&k2, step / 2.))?);
                let k4 = fitness(&probabilities(&advance(&k3, step))?);
                (0..n)
                    .map(|i| k1[i] / 6. + k2[i] / 3. + k3[i] / 3. + k4[i] / 6.)
                    .collect()
            }
        };
        logs = advance(&slope, step);
        path.push(probabilities(&logs)?);
    }
    Ok(path)
}

/// Alternating full-tree counterfactual regret minimization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CfrVariant {
    /// Tammelin's CFR+. Clip cumulative regret at zero after each pass.
    Plus,
    /// Brown and Sandholm's Linear CFR. Retain signed regrets and weight
    /// each increment by its one-based iteration number.
    Linear,
}

/// Weight for accumulating *strategies*, separate from regret weighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Averaging {
    Uniform,
    Linear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CfrConfig {
    pub variant: CfrVariant,
    pub averaging: Averaging,
    pub iterations: usize,
    /// Positive interval between diagnostics. Always include the final iterate.
    pub trace_every: usize,
}

impl Default for CfrConfig {
    fn default() -> Self {
        Self {
            variant: CfrVariant::Plus,
            averaging: Averaging::Linear,
            iterations: 10_000,
            trace_every: 1000,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CfrSnapshot {
    pub iteration: usize,
    /// Exact best-response gains against the average behavioral strategies.
    /// Two-player zero-sum exploitability is half of NashConv.
    pub gap: NashGap,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CfrResult {
    /// Reach-weighted average action probabilities indexed by information set.
    /// In normal form the rows are the row and column strategies, respectively.
    pub strategy: Matrix,
    pub trace: Vec<CfrSnapshot>,
}

/// A perfect-recall two-player extensive game. Information-set IDs are
/// globally dense from zero. The same ID requires the same player (0 or 1),
/// ordered actions and history of that player's own information sets/actions.
#[derive(Debug, Clone, PartialEq)]
pub enum GameTree {
    Terminal([f64; 2]),
    /// Pairs of probability and successor.
    Chance(Vec<(f64, Self)>),
    Decision {
        player: usize,
        info_set: usize,
        actions: Vec<Self>,
    },
}

// Each action extends the player's unique parent sequence. Sequence 0
// denotes the empty history for either player. A first visit to a set must
// follow its parent, so reverse discovery order is a valid backward pass.
struct CfrSet {
    id: usize,
    player: usize,
    parent: usize,
    actions: std::ops::Range<usize>,
}

struct SequenceGame {
    sets: Vec<CfrSet>,
    sequences: usize,
    // Last sequence for each player, terminal utilities times chance reach.
    outcomes: Vec<([usize; 2], [f64; 2])>,
}

impl SequenceGame {
    fn compile(root: &GameTree) -> Result<Self, Error> {
        let mut game = Self {
            sets: Vec::new(),
            sequences: 1,
            outcomes: Vec::new(),
        };
        let mut indices = std::collections::HashMap::<usize, usize>::new();
        let mut stack = vec![(root, [0, 0], 1.)];
        while let Some((node, history, chance)) = stack.pop() {
            match node {
                GameTree::Terminal(payoff) => {
                    if !payoff.iter().all(|v| v.is_finite()) {
                        return Err(Error::InvalidPayoff);
                    }
                    game.outcomes.push((history, payoff.map(|v| chance * v)));
                }
                GameTree::Chance(branches) => {
                    let probabilities: Vec<_> = branches.iter().map(|b| b.0).collect();
                    simplex(&probabilities, branches.len()).map_err(|_| Error::InvalidTree)?;
                    for (weight, child) in branches {
                        stack.push((child, history, chance * weight));
                    }
                }
                GameTree::Decision {
                    player,
                    info_set,
                    actions,
                } => {
                    let (p, id) = (*player, *info_set);
                    if p > 1 || actions.is_empty() {
                        return Err(Error::InvalidTree);
                    }
                    let index = *indices.entry(id).or_insert_with(|| {
                        let first = game.sequences;
                        game.sequences += actions.len();
                        game.sets.push(CfrSet {
                            id,
                            player: p,
                            parent: history[p],
                            actions: first..game.sequences,
                        });
                        game.sets.len() - 1
                    });
                    let set = &game.sets[index];
                    if set.player != p
                        || set.parent != history[p]
                        || set.actions.len() != actions.len()
                    {
                        return Err(Error::InvalidTree);
                    }
                    for (seq, child) in set.actions.clone().zip(actions) {
                        let mut next = history;
                        next[p] = seq;
                        stack.push((child, next, chance));
                    }
                }
            }
        }
        if game.sets.iter().any(|set| set.id >= game.sets.len()) {
            return Err(Error::InvalidTree);
        }
        Ok(game)
    }

    fn realization(&self, strategy: &[Vec<f64>], reach: &mut [f64]) {
        reach[0] = 1.;
        for set in &self.sets {
            for (seq, probability) in set.actions.clone().zip(&strategy[set.id]) {
                reach[seq] = reach[set.parent] * probability;
            }
        }
    }

    // With a policy, propagate its expected value and leave instantaneous
    // counterfactual regrets in the action slots. Without one, maximize once
    // per information set *after* pooling its indistinguishable histories.
    fn backward(
        &self,
        player: usize,
        reach: &[f64],
        policy: Option<&[Vec<f64>]>,
        values: &mut [f64],
    ) -> Result<f64, Error> {
        values.fill(0.);
        for (history, payoff) in &self.outcomes {
            values[history[player]] += payoff[player] * reach[history[1 - player]];
        }
        for set in self.sets.iter().rev().filter(|s| s.player == player) {
            let actions = &mut values[set.actions.clone()];
            let value = if let Some(policy) = policy {
                let expected = dot(actions, &policy[set.id]);
                for v in actions {
                    *v -= expected;
                }
                expected
            } else {
                actions.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            };
            values[set.parent] += value;
        }
        if !values.iter().all(|v| v.is_finite()) {
            return Err(Error::NumericalLimit);
        }
        Ok(values[0])
    }

    fn gap(&self, strategy: &[Vec<f64>]) -> Result<NashGap, Error> {
        let mut reach = vec![0.; self.sequences];
        let mut values = vec![0.; self.sequences];
        self.realization(strategy, &mut reach);
        let row_value = self.backward(0, &reach, Some(strategy), &mut values)?;
        let col_value = self.backward(1, &reach, Some(strategy), &mut values)?;
        let row_gain = (self.backward(0, &reach, None, &mut values)? - row_value).max(0.);
        let col_gain = (self.backward(1, &reach, None, &mut values)? - col_value).max(0.);
        let nash_conv = row_gain + col_gain;
        if !nash_conv.is_finite() {
            return Err(Error::NumericalLimit);
        }
        Ok(NashGap {
            row_value,
            col_value,
            row_gain,
            col_gain,
            nash_conv,
        })
    }

    fn solve(&self, config: CfrConfig) -> Result<CfrResult, Error> {
        if config.iterations == 0 || config.trace_every == 0 {
            return Err(Error::InvalidConfig);
        }
        let mut regrets = vec![0.; self.sequences];
        let mut delta = vec![0.; self.sequences];
        let mut reach = vec![0.; self.sequences];
        let mut strategy = vec![Vec::new(); self.sets.len()];
        let mut totals = strategy.clone();
        for set in &self.sets {
            let n = set.actions.len();
            strategy[set.id] = vec![1. / n as f64; n];
            totals[set.id] = vec![0.; n];
        }
        let mut result = CfrResult {
            strategy: Vec::new(),
            trace: Vec::new(),
        };
        for t in 1..=config.iterations {
            let weight = match config.averaging {
                Averaging::Uniform => 1.,
                Averaging::Linear => t as f64,
            };
            for p in 0..2 {
                self.realization(&strategy, &mut reach);
                self.backward(p, &reach, Some(&strategy), &mut delta)?;
                for set in &self.sets {
                    if set.player != p {
                        // Average the opponent policy actually faced on this
                        // pass, weighted by its own reach (excluding chance).
                        for (seq, total) in set.actions.clone().zip(&mut totals[set.id]) {
                            *total += weight * reach[seq];
                        }
                        continue;
                    }
                    let policy = &mut strategy[set.id];
                    for (seq, prob) in set.actions.clone().zip(policy.iter_mut()) {
                        let regret = match config.variant {
                            CfrVariant::Plus => (regrets[seq] + delta[seq]).max(0.),
                            CfrVariant::Linear => regrets[seq] + t as f64 * delta[seq],
                        };
                        if !regret.is_finite() {
                            return Err(Error::NumericalLimit);
                        }
                        regrets[seq] = regret;
                        *prob = regret.max(0.);
                    }
                    normalize_or_uniform(policy)?;
                }
            }
            if t % config.trace_every == 0 || t == config.iterations {
                result.strategy.clone_from(&totals);
                for policy in &mut result.strategy {
                    normalize_or_uniform(policy)?;
                }
                result.trace.push(CfrSnapshot {
                    iteration: t,
                    gap: self.gap(&result.strategy)?,
                });
            }
        }
        Ok(result)
    }
}

fn normalize_or_uniform(policy: &mut [f64]) -> Result<(), Error> {
    if policy.iter().all(|&x| x == 0.) {
        policy.fill(1. / policy.len() as f64);
        Ok(())
    } else {
        normalize(policy)
    }
}

/// Solve a bimatrix game. Pass B = −A for zero-sum games or B = Aᵀ for
/// symmetric games. Regret minimization guarantees equilibrium convergence
/// in two-player zero-sum games. Check the returned gaps in general-sum games.
pub fn normal_form_cfr(
    a: &[Vec<f64>],
    b: &[Vec<f64>],
    config: CfrConfig,
) -> Result<CfrResult, Error> {
    let (m, n) = bimatrix(a, b)?;
    let mut game = SequenceGame {
        sets: vec![
            CfrSet {
                id: 0,
                player: 0,
                parent: 0,
                actions: 1..1 + m,
            },
            CfrSet {
                id: 1,
                player: 1,
                parent: 0,
                actions: 1 + m..1 + m + n,
            },
        ],
        sequences: 1 + m + n,
        outcomes: Vec::with_capacity(m * n),
    };
    for (i, row) in a.iter().enumerate() {
        for (j, &value) in row.iter().enumerate() {
            game.outcomes.push(([1 + i, 1 + m + j], [value, b[i][j]]));
        }
    }
    game.solve(config)
}

/// Run alternating CFR on a perfect-recall tree. Each iteration takes
/// linear time in the number of leaves and distinct information-set actions.
pub fn extensive_form_cfr(tree: &GameTree, config: CfrConfig) -> Result<CfrResult, Error> {
    SequenceGame::compile(tree)?.solve(config)
}

/// Evaluate both exact pure best responses by sequence-form backward induction.
pub fn verify_extensive_equilibrium(
    tree: &GameTree,
    strategy: &[Vec<f64>],
) -> Result<NashGap, Error> {
    let game = SequenceGame::compile(tree)?;
    if strategy.len() != game.sets.len() {
        return Err(Error::InvalidSize);
    }
    for set in &game.sets {
        simplex(&strategy[set.id], set.actions.len())?;
    }
    game.gap(strategy)
}

/// Standard two-player Kuhn poker. Each player antes one chip and receives
/// one card from J, Q, K without replacement. Player 0's game value is −1/18.
/// Information sets by private card in ascending order are 0..3 (opening),
/// 3..6 (check-bet), 6..9 (check), 9..12 (bet). Legal action order is
/// check then bet, or fold then call. Bets cost one chip.
pub fn kuhn_poker() -> GameTree {
    let terminal = |v: f64| GameTree::Terminal([v, -v]);
    let decision = |player, info_set, passive, aggressive| GameTree::Decision {
        player,
        info_set,
        actions: vec![passive, aggressive],
    };
    let mut deals = Vec::new();
    for i in 0..3 {
        for j in 0..3 {
            if i == j {
                continue;
            }
            let showdown = if i > j { 1. } else { -1. };
            let check_bet = decision(0, 3 + i, terminal(-1.), terminal(2. * showdown));
            let check = decision(1, 6 + j, terminal(showdown), check_bet);
            let bet = decision(1, 9 + j, terminal(1.), terminal(2. * showdown));
            deals.push((1. / 6., decision(0, i, check, bet)));
        }
    }
    GameTree::Chance(deals)
}

// Skew symmetry makes x and -Mx complementary for every feasible x.
// By strict complementarity, some equilibrium has x_i - (Mx)_i > 0
// simultaneously for all i. Its support contains every feasible support:
// for feasible x,y both xᵀMy and yᵀMx are nonpositive and sum to zero.
//
// Find such a witness with a slack-basis simplex tableau:
// max t subject to Mx ≤ 0, (M-I)x + t ≤ 0, sum x ≤ 1, x,t ≥ 0.
// Only a positive t is needed. The objective row once t enters is just
// the row of its basic variable, with the opposite sign.
fn equilibrium_support(m: &[Vec<f64>], rule: PivotRule) -> Result<(Vec<usize>, Vec<f64>), Error> {
    let n = m.len();
    let rhs = 3 * n + 2;
    let mut rows = vec![vec![0.; rhs + 1]; 2 * n + 1];
    let basis: Vec<_> = (n + 1..rhs).collect();
    for (row, &label) in rows.iter_mut().zip(&basis) {
        row[label] = 1.;
    }
    for (i, payoffs) in m.iter().enumerate() {
        rows[i][..n].copy_from_slice(payoffs);
        rows[n + i][..n].copy_from_slice(payoffs);
        rows[n + i][i] -= 1.;
        rows[n + i][n] = 1.;
    }
    rows[2 * n][..n].fill(1.);
    rows[2 * n][rhs] = 1.;
    let mut tableau = Tableau {
        rows,
        basis,
        slack_start: n + 1,
    };
    let mut seen = std::collections::HashSet::new();
    loop {
        if !seen.insert(tableau.basis.clone()) {
            return Err(Error::NoConvergence);
        }
        let enter = if let Some(i) = tableau.basis.iter().position(|&id| id == n) {
            let objective = &tableau.rows[i];
            let t = objective[rhs];
            if t > 1e-13 {
                let x = tableau.strategy(0, n)?;
                let support: Vec<_> = (0..n).filter(|&j| x[j] > t * 0.5).collect();
                for (j, row) in m.iter().enumerate() {
                    let v = dot(row, &x);
                    if (x[j] > t * 0.5 && v.abs() > 1e-10) || (x[j] <= t * 0.5 && v > -t * 0.5) {
                        return Err(Error::NumericalLimit);
                    }
                }
                let mut weights: Vec<f64> = support.iter().map(|&j| x[j]).collect();
                normalize(&mut weights)?;
                return Ok((support, weights));
            }
            let mut candidates = (0..rhs).filter(|&j| objective[j] < -64. * f64::EPSILON);
            match rule {
                PivotRule::LargestZeroStep => {
                    candidates.min_by(|&a, &b| objective[a].total_cmp(&objective[b]))
                }
                PivotRule::Lexicographic => candidates.next(),
            }
            .ok_or(Error::NumericalLimit)?
        } else {
            n
        };
        tableau.pivot(enter, rule)?;
    }
}

// Orthonormalize the binding rows on the sum-one hyperplane. This removes
// redundant equalities (including clones) and gives a well-conditioned
// log-partition Hessian at the uniform start. Keep the triangular factor
// to recover multipliers of the original inequalities.
struct EntropyFace {
    rows: Matrix,
    rhs: Vec<f64>,
    factors: Matrix,
    labels: Vec<usize>,
    size: usize,
}

impl EntropyFace {
    fn new(rows: &[Vec<f64>], binding: &[usize]) -> Self {
        let size = rows[0].len();
        let mut face = Self {
            rows: vec![],
            rhs: vec![],
            factors: vec![],
            labels: vec![],
            size,
        };
        for &label in binding {
            let mut r = rows[label].clone();
            let mean = r.iter().sum::<f64>() / size as f64;
            for x in &mut r {
                *x -= mean;
            }
            let mut factors = vec![0.; face.rows.len()];
            for _ in 0..2 {
                for (u, coefficient) in face.rows.iter().zip(&mut factors) {
                    let c = dot(u, &r);
                    *coefficient += c;
                    for (x, y) in r.iter_mut().zip(u) {
                        *x -= c * y;
                    }
                }
            }
            let norm = dot(&r, &r).sqrt();
            if norm > 1e-12 {
                let b = (-mean - dot(&factors, &face.rhs)) / norm;
                face.rhs.push(b);
                face.rows.push(r.iter().map(|x| x / norm).collect());
                factors.push(norm);
                face.factors.push(factors);
                face.labels.push(label);
            }
        }
        face
    }

    // D(λ) = log Σ exp(−Uᵀλ) + bᵀλ, ∇D = b − Ux,
    // ∇²D = U (diag(x) − xxᵀ) Uᵀ.
    fn dual(&self, lambda: &[f64]) -> (f64, Vec<f64>) {
        let mut x = vec![0.; self.size];
        for (u, &weight) in self.rows.iter().zip(lambda) {
            for (v, c) in x.iter_mut().zip(u) {
                *v -= weight * c;
            }
        }
        let max = x.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        for v in &mut x {
            *v = (*v - max).exp();
        }
        let sum = x.iter().sum::<f64>();
        for v in &mut x {
            *v /= sum;
        }
        (max + sum.ln() + dot(lambda, &self.rhs), x)
    }

    fn maximize(&self) -> Result<(Vec<f64>, Vec<f64>), Error> {
        let mut lambda = vec![0.; self.rows.len()];
        for _ in 0..100 {
            let (value, x) = self.dual(&lambda);
            let means: Vec<f64> = self.rows.iter().map(|u| dot(u, &x)).collect();
            let error: Vec<f64> = means.iter().zip(&self.rhs).map(|(v, b)| v - b).collect();
            if error.iter().all(|v| v.abs() < 2e-14) {
                // Solve Rᵀ μ = λ to test KKT signs in the original basis.
                for i in (0..lambda.len()).rev() {
                    lambda[i] /= self.factors[i][i];
                    for j in 0..i {
                        lambda[j] -= self.factors[i][j] * lambda[i];
                    }
                }
                return Ok((x, lambda));
            }
            let hessian: Matrix = self
                .rows
                .iter()
                .zip(&means)
                .map(|(u, &mu)| {
                    let cov: Vec<_> = u.iter().zip(&x).map(|(v, p)| p * (v - mu)).collect();
                    self.rows.iter().map(|v| dot(v, &cov)).collect()
                })
                .collect();
            let step = solve_linear(hessian, error.clone(), 1e-18).ok_or(Error::NumericalLimit)?;
            let decrease = dot(&step, &error);
            let mut scale = 1.;
            loop {
                let next: Vec<_> = lambda
                    .iter()
                    .zip(&step)
                    .map(|(v, d)| v + scale * d)
                    .collect();
                if self.dual(&next).0 <= value - 1e-4 * scale * decrease + 1e-14 {
                    lambda = next;
                    break;
                }
                scale *= 0.5;
                if scale < 1e-16 {
                    return Err(Error::NoConvergence);
                }
            }
        }
        Err(Error::NoConvergence)
    }
}

// Starting at a strictly feasible point on the maximal support, move
// toward the entropy maximum on the current face until a new inequality
// binds. Release an inequality if its multiplier has the wrong sign.
// Feasibility and nonnegative multipliers certify the global optimum
// by concavity. Equalities are exactly the rows in the maximal support.
fn max_entropy_strategy(m: &[Vec<f64>]) -> Result<Vec<f64>, Error> {
    let n = m.len();
    let scale = m.iter().flatten().map(|v| v.abs()).fold(0., f64::max);
    if scale == 0. {
        return Ok(vec![1. / n as f64; n]);
    }
    let scaled: Matrix = m
        .iter()
        .map(|row| row.iter().map(|v| v / scale).collect())
        .collect();
    // At the origin 2n constraints bind simultaneously. Prefer large
    // degenerate pivots to limit roundoff. Retry with full lexicographic
    // ordering on cycling or failure of the strict-complementarity check.
    let (support, mut current) = equilibrium_support(&scaled, PivotRule::LargestZeroStep)
        .or_else(|_| equilibrium_support(&scaled, PivotRule::Lexicographic))?;
    let rows: Matrix = scaled
        .iter()
        .map(|r| support.iter().map(|&j| r[j]).collect())
        .collect();
    let mut binding = support.clone();
    for _ in 0..(8 * n * n + 1) {
        let face = EntropyFace::new(&rows, &binding);
        let (target, multipliers) = face.maximize()?;
        let mut step = 1.;
        let mut blocker = None;
        for (i, row) in rows.iter().enumerate() {
            let end = dot(row, &target);
            if end > 1e-12 && !binding.contains(&i) {
                let start = dot(row, &current).min(0.);
                let distance = -start / (end - start);
                if distance < step {
                    step = distance;
                    blocker = Some(i);
                }
            }
        }
        if let Some(i) = blocker {
            for (v, to) in current.iter_mut().zip(target) {
                *v += step * (to - *v);
            }
            binding.push(i);
            continue;
        }
        if let Some((&drop, _)) = face
            .labels
            .iter()
            .zip(&multipliers)
            .filter(|(i, mu)| **mu < -1e-12 && !support.contains(i))
            .min_by(|a, b| a.1.total_cmp(b.1))
        {
            binding.retain(|&i| i != drop);
            current = target;
            continue;
        }
        let mut strategy = vec![0.; n];
        for (&j, v) in support.iter().zip(target) {
            strategy[j] = v;
        }
        simplex(&strategy, n)?;
        if scaled.iter().any(|row| dot(row, &strategy) > 1e-11) {
            return Err(Error::NoConvergence);
        }
        return Ok(strategy);
    }
    Err(Error::NoConvergence)
}

fn centered_game(payoff: &[Vec<f64>]) -> Result<Matrix, Error> {
    let n = square(payoff)?;
    let rates = payoff[0][0] == 0.5;
    let mut m = vec![vec![0.; n]; n];
    for (i, row) in payoff.iter().enumerate() {
        if row[i] != if rates { 0.5 } else { 0. } {
            return Err(Error::InvalidPayoff);
        }
        for (j, &a) in row[..i].iter().enumerate() {
            let b = payoff[j][i];
            let v = if rates {
                if !(0.0..=1.0).contains(&a)
                    || !(0.0..=1.0).contains(&b)
                    || (a + b - 1.).abs() > 1e-12
                {
                    return Err(Error::InvalidPayoff);
                }
                (a - b) * 0.5
            } else {
                if (a + b).abs() > 1e-12 * a.abs().max(b.abs()) {
                    return Err(Error::InvalidPayoff);
                }
                a - (a + b) * 0.5
            };
            m[i][j] = v;
            m[j][i] = -v;
        }
    }
    Ok(m)
}

#[derive(Debug, Clone, PartialEq)]
pub struct NashAveraging {
    pub strategy: Vec<f64>,
    /// Centered expected score of each agent against the equilibrium.
    pub ratings: Vec<f64>,
    /// Shannon entropy of the returned distribution over agent indices.
    pub entropy: f64,
    /// Expected positive payoff of two independent equilibrium draws.
    pub effective_diversity: f64,
}

fn rate_strategy(m: &[Vec<f64>], strategy: Vec<f64>) -> Result<NashAveraging, Error> {
    simplex(&strategy, m.len())?;
    let ratings: Vec<_> = m.iter().map(|r| dot(r, &strategy)).collect();
    let effective_diversity = m
        .iter()
        .zip(&strategy)
        .map(|(row, p)| {
            p * row
                .iter()
                .zip(&strategy)
                .map(|(v, q)| v.max(0.) * q)
                .sum::<f64>()
        })
        .sum::<f64>();
    if !effective_diversity.is_finite() || ratings.iter().any(|v| !v.is_finite()) {
        return Err(Error::NumericalLimit);
    }
    let entropy = -strategy
        .iter()
        .filter(|&&p| p > 0.)
        .map(|p| p * p.ln())
        .sum::<f64>();
    Ok(NashAveraging {
        strategy,
        ratings,
        entropy,
        effective_diversity,
    })
}

/// Nash-Averaging (Balduzzi et al., 2018). Maximize Shannon entropy over
/// x ≥ 0, Σx = 1, Mx ≤ 0. Accept either skew-symmetric payoffs or pairwise
/// win rates with diagonal 1/2 and complementary entries (centered at 1/2).
/// The active-set solver checks feasibility to 1e−11 in max-payoff units.
/// Entropy here counts each action label, including duplicate agents.
pub fn nash_averaging(payoff: &[Vec<f64>]) -> Result<NashAveraging, Error> {
    let m = centered_game(payoff)?;
    rate_strategy(&m, max_entropy_strategy(&m)?)
}

/// Rectified Nash effective diversity Σᵢⱼ xᵢ xⱼ max(0, Mᵢⱼ) at the
/// maximum-entropy equilibrium over agent indices.
pub fn effective_diversity(payoff: &[Vec<f64>]) -> Result<f64, Error> {
    Ok(nash_averaging(payoff)?.effective_diversity)
}

/// Maximize entropy over distinct payoff profiles, splitting each class's
/// mass uniformly among its members. Duplicating a row also duplicates its
/// column by skew symmetry. The reduced game is therefore unchanged, and
/// summing over a class recovers exactly its old contribution to both Mx
/// and xᵀ max(M, 0) x. This remains true on nonunique equilibrium faces
/// where maximizing entropy over individual labels can change both scores.
pub fn clone_invariant_nash_averaging(payoff: &[Vec<f64>]) -> Result<NashAveraging, Error> {
    let m = centered_game(payoff)?;
    let mut representatives: Vec<usize> = Vec::new();
    let mut classes = Vec::new();
    let mut sizes = Vec::new();
    for (i, row) in m.iter().enumerate() {
        let class = representatives
            .iter()
            .position(|&j| row == &m[j])
            .unwrap_or_else(|| {
                representatives.push(i);
                sizes.push(0usize);
                representatives.len() - 1
            });
        classes.push(class);
        sizes[class] += 1;
    }
    let reduced: Matrix = representatives
        .iter()
        .map(|&i| representatives.iter().map(|&j| m[i][j]).collect())
        .collect();
    let mix = max_entropy_strategy(&reduced)?;
    let strategy = classes.iter().map(|&c| mix[c] / sizes[c] as f64).collect();
    rate_strategy(&m, strategy)
}

#[derive(Debug, Clone, PartialEq)]
pub struct CloneReport {
    /// Maximum absolute rating change under class-based entropy.
    pub rating_error: f64,
    pub diversity_error: f64,
    /// Corresponding changes with entropy over individual labels.
    pub label_rating_error: f64,
    pub label_diversity_error: f64,
    /// Signed change in each original agent's uniform-opponent rating.
    pub uniform_rating_changes: Vec<f64>,
}

impl CloneReport {
    /// Verify the class-based ratings and effective diversity in payoff units.
    pub fn invariant(&self, tolerance: f64) -> bool {
        tolerance.is_finite() && self.rating_error <= tolerance && self.diversity_error <= tolerance
    }
}

/// Append one copy of `agent` in memory and recompute all three evaluations.
/// Positive entries of `uniform_rating_changes` quantify clone inflation.
pub fn verify_clone_invariance(payoff: &[Vec<f64>], agent: usize) -> Result<CloneReport, Error> {
    let m = centered_game(payoff)?;
    let n = m.len();
    if agent >= n {
        return Err(Error::InvalidSize);
    }
    let mut cloned = m.clone();
    for row in &mut cloned {
        row.push(row[agent]);
    }
    cloned.push(cloned[agent].clone());
    let compare = |before: NashAveraging, after: NashAveraging| {
        let rating_error = before
            .ratings
            .iter()
            .chain([&before.ratings[agent]])
            .zip(&after.ratings)
            .map(|(x, y)| (x - y).abs())
            .fold(0., f64::max);
        (
            rating_error,
            (before.effective_diversity - after.effective_diversity).abs(),
        )
    };
    let (rating_error, diversity_error) = compare(
        clone_invariant_nash_averaging(&m)?,
        clone_invariant_nash_averaging(&cloned)?,
    );
    let (label_rating_error, label_diversity_error) =
        compare(nash_averaging(&m)?, nash_averaging(&cloned)?);
    let uniform_rating_changes = m
        .iter()
        .map(|row| {
            let mean = row.iter().map(|v| v / n as f64).sum::<f64>();
            (row[agent] - mean) / (n + 1) as f64
        })
        .collect();
    Ok(CloneReport {
        rating_error,
        diversity_error,
        label_rating_error,
        label_diversity_error,
        uniform_rating_changes,
    })
}

fn pairwise_kernel(features: &[Vec<f64>], similarity: impl Fn(&[f64], &[f64]) -> f64) -> Matrix {
    let mut k = vec![vec![0.; features.len()]; features.len()];
    for (i, x) in features.iter().enumerate() {
        k[i][i] = 1.;
        for (j, y) in features[..i].iter().enumerate() {
            k[i][j] = similarity(x, y);
            k[j][i] = k[i][j];
        }
    }
    k
}

/// Gram matrix of unit-length payoff profiles or behavioral feature vectors.
/// A zero vector has undefined cosine similarity.
pub fn cosine_kernel(features: &[Vec<f64>]) -> Result<Matrix, Error> {
    shape(features)?;
    let mut unit = features.to_vec();
    for x in &mut unit {
        let scale = x.iter().map(|v| v.abs()).fold(0., f64::max);
        if scale == 0. {
            return Err(Error::InvalidKernel);
        }
        for v in x.iter_mut() {
            *v /= scale;
        }
        let norm = dot(x, x).sqrt();
        for v in x {
            *v /= norm;
        }
    }
    Ok(pairwise_kernel(&unit, |x, y| dot(x, y).clamp(-1., 1.)))
}

/// Gaussian kernel exp(−‖xᵢ − xⱼ‖² / (2 bandwidth²)) on feature rows.
pub fn rbf_kernel(features: &[Vec<f64>], bandwidth: f64) -> Result<Matrix, Error> {
    shape(features)?;
    if !bandwidth.is_finite() || bandwidth <= 0. {
        return Err(Error::InvalidConfig);
    }
    Ok(pairwise_kernel(features, |x, y| {
        let mut squared = 0.;
        for (a, b) in x.iter().zip(y) {
            let d = if (a - b).is_finite() {
                (a - b) / bandwidth
            } else {
                a / bandwidth - b / bandwidth
            };
            squared += d * d;
        }
        (-0.5 * squared).exp()
    }))
}

// Check the one- and two-dimensional principal minors before factoring.
// The higher-dimensional PSD test is performed by each factorization.
fn kernel_size(k: &[Vec<f64>]) -> Result<usize, Error> {
    let n = square(k)?;
    for (i, row) in k.iter().enumerate() {
        if row[i] < 0. {
            return Err(Error::InvalidKernel);
        }
        for (j, &v) in row[..i].iter().enumerate() {
            if v != k[j][i]
                || (v != 0.
                    && (row[i] == 0.
                        || k[j][j] == 0.
                        || v.abs() / row[i].sqrt() / k[j][j].sqrt() > 1. + 32. * f64::EPSILON))
            {
                return Err(Error::InvalidKernel);
            }
        }
    }
    Ok(n)
}

// Cyclic Jacobi rotations. Return the spectrum divided by a common scale
// so that neither the trace nor a large leading eigenvalue can overflow.
fn kernel_spectrum(k: &[Vec<f64>]) -> Result<(Vec<f64>, f64), Error> {
    let n = kernel_size(k)?;
    let peak = (0..n).map(|i| k[i][i]).fold(0., f64::max);
    let scale = if peak > f64::MAX / (4. * n as f64) || (peak > 0. && peak < f64::MIN_POSITIVE) {
        peak
    } else {
        1.
    };
    let mut a: Matrix = k
        .iter()
        .map(|row| row.iter().map(|v| v / scale).collect())
        .collect();
    // Track the magnitude of the updates to each diagonal separately.
    // This distinguishes cancellation at a null eigenvalue from a small
    // but well-resolved input such as a diagonal kernel of varying quality.
    let mut magnitude: Vec<_> = (0..n).map(|i| a[i][i]).collect();
    for _ in 0..64 {
        let mut changed = false;
        for p in 0..n {
            for q in p + 1..n {
                let off = a[p][q];
                if off.abs() <= f64::EPSILON * a[p][p].abs().sqrt() * a[q][q].abs().sqrt() {
                    continue;
                }
                changed = true;
                let half_gap = (a[q][q] - a[p][p]) * 0.5;
                // Choose the root with |tan(theta)| <= 1, avoiding cancellation.
                let t = off / (half_gap + half_gap.hypot(off).copysign(half_gap));
                let c = 1. / t.hypot(1.);
                let s = t * c;
                let shift = t * off;
                magnitude[p] += shift.abs();
                magnitude[q] += shift.abs();
                a[p][p] -= shift;
                a[q][q] += shift;
                a[p][q] = 0.;
                a[q][p] = 0.;
                for i in 0..n {
                    if i != p && i != q {
                        let (u, v) = (a[i][p], a[i][q]);
                        a[i][p] = c * u - s * v;
                        a[i][q] = s * u + c * v;
                        a[p][i] = a[i][p];
                        a[q][i] = a[i][q];
                    }
                }
            }
        }
        if !changed {
            let mut values = Vec::with_capacity(n);
            for (i, row) in a.iter().enumerate() {
                let tol = 16. * n as f64 * f64::EPSILON * magnitude[i];
                if row[i] < -tol {
                    return Err(Error::InvalidKernel);
                }
                values.push(if row[i] <= tol { 0. } else { row[i] });
            }
            values.sort_by(|x, y| y.total_cmp(x));
            return Ok((values, scale));
        }
    }
    Err(Error::NoConvergence)
}

/// Descending eigenvalues of K / tr(K), including zeros. Requires a
/// symmetric PSD kernel of positive trace. Roundoff-sized null modes
/// are removed before renormalization.
pub fn vendi_eigenvalues(kernel: &[Vec<f64>]) -> Result<Vec<f64>, Error> {
    let (mut values, _) = kernel_spectrum(kernel)?;
    let peak = values[0];
    if peak == 0. {
        return Err(Error::InvalidKernel);
    }
    for v in &mut values {
        *v /= peak;
    }
    normalize(&mut values)?;
    Ok(values)
}

/// Vendi score of order q > 0 (Friedman & Dieng), including the Shannon
/// limit at one and reciprocal spectral radius at positive infinity.
pub fn vendi_score(kernel: &[Vec<f64>], q: f64) -> Result<f64, Error> {
    if q.is_nan() || q <= 0. {
        return Err(Error::InvalidConfig);
    }
    let values = vendi_eigenvalues(kernel)?;
    let peak = values[0];
    let positive = values.iter().copied().filter(|&v| v > 0.);
    let score = if q.is_infinite() {
        1. / peak
    } else if q == 1. {
        (-positive.map(|v| v * v.ln()).sum::<f64>()).exp()
    } else if (q - 1.).abs() < 0.125 {
        // Sum v^q − v instead of subtracting nearly equal numbers after summing.
        let delta = positive
            .map(|v| v * ((q - 1.) * v.ln()).exp_m1())
            .sum::<f64>();
        (delta.ln_1p() / (1. - q)).exp()
    } else {
        let scaled = positive.map(|v| (v / peak).powf(q)).sum::<f64>();
        (scaled.ln() / (1. - q) + (q / (1. - q)) * peak.ln()).exp()
    };
    Ok(score.clamp(1., values.len() as f64))
}

// Pivoted Cholesky in correlation coordinates. At each step the determinant
// ratio from adding i is exactly its Schur diagonal times its original L_ii.
// Completing the factorization also checks PSD outside the requested prefix.
fn pivoted_log_det(l: &[Vec<f64>], order: &mut [usize]) -> Result<f64, Error> {
    let mut a = l.to_vec();
    for (pos, &i) in order.iter().enumerate() {
        a[i][i] = if l[i][i] == 0. { 0. } else { 1. };
        for &j in &order[..pos] {
            if l[i][j] != 0. {
                a[i][j] = l[i][j] / l[i][i].sqrt() / l[j][j].sqrt();
                a[j][i] = a[i][j];
            }
        }
    }
    let tol = 16. * f64::EPSILON * order.len() as f64;
    let mut log_det = 0.;
    for start in 0..order.len() {
        let remaining = &mut order[start..];
        let mut best = f64::NEG_INFINITY;
        let mut pivot = 0;
        for (pos, &i) in remaining.iter().enumerate() {
            if a[i][i] > tol {
                let gain = a[i][i].ln() + l[i][i].ln();
                if gain > best || (gain == best && i < remaining[pivot]) {
                    best = gain;
                    pivot = pos;
                }
            }
        }
        if best == f64::NEG_INFINITY {
            for &i in remaining.iter() {
                if remaining.iter().any(|&j| a[i][j].abs() > tol) {
                    return Err(Error::InvalidKernel);
                }
            }
            remaining.sort_unstable();
            return Ok(f64::NEG_INFINITY);
        }
        log_det += best;
        remaining.swap(0, pivot);
        let p = remaining[0];
        for (pos, &i) in remaining.iter().enumerate().skip(1) {
            let factor = a[i][p] / a[p][p];
            for &j in &remaining[pos..] {
                let v = (-factor).mul_add(a[p][j], a[i][j]);
                if !v.is_finite() || v.abs() > 1. + tol {
                    return Err(Error::InvalidKernel);
                }
                a[i][j] = v;
                a[j][i] = v;
            }
        }
    }
    Ok(log_det)
}

/// DPP log volume ln det(L_S) for distinct indices. The empty subset
/// has log volume zero and a numerically singular subset has −∞.
pub fn dpp_log_det(kernel: &[Vec<f64>], subset: &[usize]) -> Result<f64, Error> {
    let n = kernel_size(kernel)?;
    let mut ids = subset.to_vec();
    ids.sort_unstable();
    if ids.last().is_some_and(|&i| i >= n) || ids.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::InvalidSize);
    }
    if ids.len() < n {
        pivoted_log_det(kernel, &mut (0..n).collect::<Vec<_>>())?;
    }
    pivoted_log_det(kernel, &mut ids)
}

/// DPP log partition function ln det(I + L). Evaluate the spectral product
/// in log space to retain the identity shift even at very large scales.
pub fn dpp_log_normalizer(kernel: &[Vec<f64>]) -> Result<f64, Error> {
    let (values, scale) = kernel_spectrum(kernel)?;
    Ok(values
        .into_iter()
        .map(|v| {
            if (v * scale).is_finite() {
                (v * scale).ln_1p()
            } else {
                v.ln() + scale.ln()
            }
        })
        .sum())
}

/// Greedy fixed-size DPP MAP selection in pivot order. Ties favor the
/// smallest index. Beyond numerical rank all completions have zero volume.
pub fn greedy_dpp(kernel: &[Vec<f64>], k: usize) -> Result<Vec<usize>, Error> {
    let n = kernel_size(kernel)?;
    if k > n {
        return Err(Error::InvalidSize);
    }
    let mut ids: Vec<_> = (0..n).collect();
    pivoted_log_det(kernel, &mut ids)?;
    ids.truncate(k);
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(x: f64, y: f64, tol: f64) {
        assert!((x - y).abs() <= tol, "{x:?} vs {y:?}, tolerance {tol:e}");
    }

    fn rps() -> Matrix {
        vec![vec![0., 1., -1.], vec![-1., 0., 1.], vec![1., -1., 0.]]
    }

    fn rank_config(alpha: f64) -> AlphaRankConfig {
        AlphaRankConfig {
            population_size: 12,
            alpha,
            epsilon: 0.,
        }
    }

    fn assert_stationary(rank: &AlphaRank) {
        let n = rank.stationary.len();
        simplex(&rank.stationary, n).unwrap();
        for row in &rank.transition {
            simplex(row, n).unwrap();
        }
        let mut next = vec![0.; n];
        for (row, &mass) in rank.transition.iter().zip(&rank.stationary) {
            for (p, &v) in next.iter_mut().zip(row) {
                *p += mass * v;
            }
        }
        assert!(total_variation(&next, &rank.stationary) < 5e-12);
        assert!(rank.residual_l1 < 1e-11);
    }

    #[test]
    fn moran_matches_direct_finite_population_payoffs() {
        let a = vec![vec![2., -3.], vec![1., 0.25]];
        for m in 2..20 {
            let mut denominator = 1.;
            let mut exponent = 0_f64;
            for l in 1..m {
                let (mutants, residents) = (l as f64, (m - l) as f64);
                let f_mutant = (0.25 * (mutants - 1.) + residents) / (m - 1) as f64;
                let f_resident = (-3. * mutants + 2. * (residents - 1.)) / (m - 1) as f64;
                exponent += 0.7 * (f_resident - f_mutant);
                denominator += exponent.exp();
            }
            close(
                moran_fixation(&a, 0, 1, m, 0.7).unwrap(),
                1. / denominator,
                2e-15,
            );
        }
    }

    #[test]
    fn neutral_drift_is_exact_including_frequency_dependent_ties() {
        // At m=4 both players earn the same at each l, though this
        // common payoff varies with the population composition.
        let a = vec![vec![3., 0.], vec![2., -1.]];
        assert_eq!(moran_fixation(&a, 0, 1, 4, 1000.), Ok(0.25));
        assert_eq!(moran_fixation(&rps(), 0, 1, 17, 0.), Ok(1. / 17.));
        assert_eq!(fermi_fixation(0., 19, 1000.), Ok(1. / 19.));
        assert_eq!(fermi_fixation(2., 19, 0.), Ok(1. / 19.));
        close(fermi_fixation(-1e-18, 19, 1.).unwrap(), 1. / 19., 1e-16);
    }

    #[test]
    fn selection_is_stable_in_both_tails() {
        let a = vec![vec![2., 2.], vec![-1., -1.]];
        for alpha in [0.02, 0.3, 10., 1000., f64::MAX] {
            for (i, j, d) in [(0, 1, -3.), (1, 0, 3.)] {
                let rho = moran_fixation(&a, i, j, 37, alpha).unwrap();
                close(rho, fermi_fixation(d, 37, alpha).unwrap(), 1e-15);
            }
        }
        assert_eq!(fermi_fixation(-1., 10, 1000.), Ok(0.));
        assert_eq!(fermi_fixation(1., 10, 1000.), Ok(1.));
    }

    #[test]
    fn transitions_preserve_proposals_and_perturbation() {
        let mut cfg = rank_config(0.);
        for eps in [0., 0.1, 1.] {
            cfg.epsilon = eps;
            let rank = single_population_alpha_rank(&rps(), cfg).unwrap();
            assert_stationary(&rank);
            let switch = eps + (1. - eps) / 12.;
            close(rank.transition[0][1], switch / 2., 1e-15);
            close(rank.transition[0][0], 1. - switch, 1e-15);
        }
        let one = single_population_alpha_rank(&[vec![1.]], cfg).unwrap();
        assert_eq!(one.transition, vec![vec![1.]]);
        assert_eq!(one.stationary, [1.]);
    }

    #[test]
    fn tarjan_distinguishes_transient_cycles_and_two_closed_classes() {
        let mut graph = vec![vec![0.; 7]; 7];
        for (i, j) in [
            (0, 1),
            (1, 0),
            (1, 2),
            (2, 3),
            (3, 4),
            (4, 2),
            (5, 5),
            (6, 0),
            (6, 5),
        ] {
            graph[i][j] = 1.;
        }
        assert_eq!(sink_sccs(&graph).unwrap(), [vec![2, 3, 4], vec![5]]);
    }

    #[test]
    fn reducible_chain_uses_absorption_from_uniform_start() {
        // State 0 reaches state 1 on exit. State 1 loops back to 0
        // or is absorbed by 2 and 3 in a ratio of one to three.
        let p = vec![
            vec![0.5, 0.5, 0., 0.],
            vec![0.2, 0., 0.2, 0.6],
            vec![0., 0., 1., 0.],
            vec![0., 0., 0., 1.],
        ];
        let x = stationary_distribution(&p).unwrap();
        close(x[0] + x[1], 0., 0.);
        close(x[2], 0.375, 1e-14);
        close(x[3], 0.625, 1e-14);
    }

    #[test]
    fn rare_switches_below_diagonal_precision_preserve_odds() {
        let p = vec![vec![1., 2e-120], vec![3e-120, 1.]];
        let x = stationary_distribution(&p).unwrap();
        close(x[0], 0.6, 1e-15);
        close(x[1], 0.4, 1e-15);
    }

    #[test]
    fn rps_and_five_cycle_are_uniform_even_at_strong_selection() {
        for n in [3, 5] {
            let mut cycle = vec![vec![0.; n]; n];
            for (i, row) in cycle.iter_mut().enumerate() {
                for j in 1..n {
                    row[(i + j) % n] = if j <= n / 2 { 1. } else { -1. };
                }
            }
            for alpha in [0., 0.05, 2., 1000.] {
                let rank = single_population_alpha_rank(&cycle, rank_config(alpha)).unwrap();
                assert_stationary(&rank);
                assert_eq!(rank.sink_mccs, [(0..n).collect::<Vec<_>>()]);
                for mass in rank.stationary {
                    close(mass, 1. / n as f64, 1e-14);
                }
            }
        }
    }

    #[test]
    fn asymmetric_cycle_remains_one_chain_with_unequal_residence_times() {
        let a = vec![vec![0., 1., -4.], vec![-1., 0., 2.], vec![4., -2., 0.]];
        let rank = single_population_alpha_rank(&a, rank_config(0.3)).unwrap();
        assert_stationary(&rank);
        assert_eq!(rank.sink_mccs, [vec![0, 1, 2]]);
        assert!((rank.stationary[0] - rank.stationary[1]).abs() > 0.01);
        for mass in rank.limiting_stationary.unwrap() {
            close(mass, 1. / 3., 1e-15);
        }
    }

    fn cycle_and_outsider(sign: f64) -> Matrix {
        let mut a = rps();
        for (row, margin) in a.iter_mut().zip([10., 1., 1.]) {
            row.push(sign * margin);
        }
        a.push(vec![-10. * sign, -sign, -sign, 0.]);
        a
    }

    #[test]
    fn dominated_outsider_skews_uniform_ratings_but_not_sink_cycle() {
        let a = cycle_and_outsider(1.);
        assert!(dot(&a[0], &[0.25; 4]) > dot(&a[1], &[0.25; 4]));
        let rank = single_population_alpha_rank(&a, rank_config(1000.)).unwrap();
        assert_stationary(&rank);
        assert_eq!(rank.sink_mccs, [vec![0, 1, 2]]);
        assert_eq!(rank.stationary[3], 0.);
        for &v in &rank.stationary[..3] {
            close(v, 1. / 3., 1e-14);
        }
    }

    #[test]
    fn cycle_win_rates_contradict_every_additive_elo_model() {
        let rates: Matrix = cycle_and_outsider(1.)
            .iter()
            .map(|r| r.iter().map(|v| 0.5 + v / 25.).collect())
            .collect();
        // Scalar Elo log odds telescope to zero around a closed path.
        // Here each of the three terms is strictly positive.
        let circulation = [(0, 1), (1, 2), (2, 0)]
            .iter()
            .map(|&(i, j)| (rates[i][j] / rates[j][i]).ln())
            .sum::<f64>();
        assert!(circulation > 0.4);
        assert!(dot(&rates[0], &[0.25; 4]) > dot(&rates[2], &[0.25; 4]));
        let rank = single_population_alpha_rank(&rates, rank_config(1000.)).unwrap();
        assert_stationary(&rank);
        assert_eq!(rank.sink_mccs, [vec![0, 1, 2]]);
        for &mass in &rank.stationary[..3] {
            close(mass, 1. / 3., 1e-13);
        }
    }

    #[test]
    fn dominant_outsider_absorbs_cycle_as_alpha_grows() {
        let a = cycle_and_outsider(-1.);
        let sweep = alpha_sweep(&[0., 0.01, 0.1, 1., 1000.], |alpha| {
            single_population_alpha_rank(&a, rank_config(alpha))
        })
        .unwrap();
        close(sweep.steps[0].mass_outside_mccs, 0.75, 1e-14);
        let last = sweep.steps.last().unwrap();
        assert_eq!(last.stationary, [0., 0., 0., 1.]);
        assert_eq!(last.distance_to_limit, Some(0.));
        let shift = sweep.steps[sweep.largest_shift.unwrap()].change;
        assert!(shift > 0.2 && sweep.steps.iter().all(|s| s.change <= shift));
    }

    #[test]
    fn coordination_has_two_limiting_mccs_despite_finite_irreducibility() {
        let a = vec![vec![1., 0.], vec![0., 1.]];
        for rank in [
            single_population_alpha_rank(&a, rank_config(0.5)).unwrap(),
            bimatrix_alpha_rank(&a, &a, rank_config(0.5)).unwrap(),
        ] {
            assert_stationary(&rank);
            assert_eq!(rank.sink_mccs, [vec![0], vec![rank.stationary.len() - 1]]);
            assert_eq!(rank.limiting_stationary, None);
            assert_eq!(sink_sccs(&rank.transition).unwrap().len(), 1);
        }
    }

    #[test]
    fn coordination_preserves_relative_fixation_after_both_directions_underflow() {
        let a = vec![vec![2.0002, 0.], vec![0., 2.]];
        let cfg = rank_config(1000.);
        let single = single_population_alpha_rank(&a, cfg).unwrap();
        assert_stationary(&single);
        assert_eq!(single.transition, [vec![1., 0.], vec![0., 1.]]);
        // Reversing the Moran sum gives log(π0/π1) = α (m-2) (a00-a11) / 2.
        close(
            (single.stationary[0] / single.stationary[1]).ln(),
            1.,
            1e-11,
        );
        let multi = bimatrix_alpha_rank(&a, &a, cfg).unwrap();
        assert_stationary(&multi);
        // Identical-interest profile games obey Gibbs detailed balance
        // with inverse temperature α (m-1).
        close((multi.stationary[0] / multi.stationary[3]).ln(), 2.2, 1e-11);
    }

    #[test]
    fn matching_pennies_profile_chain_has_no_simultaneous_switches() {
        let a = vec![vec![1., -1.], vec![-1., 1.]];
        let b = vec![a[1].clone(), a[0].clone()];
        let rank = bimatrix_alpha_rank(&a, &b, rank_config(1000.)).unwrap();
        assert_stationary(&rank);
        assert_eq!(rank.transition[0], [0.5, 0.5, 0., 0.]);
        assert_eq!(rank.sink_mccs, [vec![0, 1, 2, 3]]);
        for v in rank.stationary {
            close(v, 0.25, 1e-15);
        }
    }

    #[test]
    fn three_population_profiles_use_mixed_radix_strides() {
        let payoffs: Matrix = (0..12)
            .map(|k| vec![(k / 6) as f64, (k / 2 % 3) as f64, (k % 2) as f64])
            .collect();
        let rank = multi_population_alpha_rank(&[2, 3, 2], &payoffs, rank_config(1000.)).unwrap();
        assert_stationary(&rank);
        assert_eq!(rank.sink_mccs, [vec![11]]);
        assert_eq!(rank.stationary[11], 1.);
        for (j, &v) in rank.transition[0].iter().enumerate() {
            assert_eq!(v, if [1, 2, 4, 6].contains(&j) { 0.25 } else { 0. });
        }
    }

    #[test]
    fn ranking_rejects_invalid_shapes_probabilities_and_parameters() {
        assert_eq!(
            stationary_distribution(&[vec![0.5]]),
            Err(Error::InvalidTransition)
        );
        assert_eq!(
            stationary_distribution(&[vec![2., -1.], vec![1., 0.]]),
            Err(Error::InvalidTransition)
        );
        assert_eq!(moran_fixation(&rps(), 0, 0, 3, 1.), Err(Error::InvalidSize));
        assert_eq!(fermi_fixation(1., 1, 1.), Err(Error::InvalidConfig));
        assert_eq!(
            single_population_alpha_rank(&rps(), rank_config(f64::NAN)),
            Err(Error::InvalidConfig)
        );
        assert_eq!(
            multi_population_alpha_rank(&[2, 2], &[vec![1., 2.]], rank_config(1.)),
            Err(Error::InvalidSize)
        );
        assert_eq!(
            alpha_sweep(&[0., 0.], |_| unreachable!()),
            Err(Error::InvalidConfig)
        );
    }

    #[test]
    fn nash_gap_uses_each_players_own_deviations() {
        let a = [vec![3., 0., -1.], vec![1., 2., 3.]];
        let b = [vec![0., 2., 1.], vec![4., 0., 1.]];
        let gap = verify_nash_equilibrium(&a, &b, &[0.25, 0.75], &[0.5, 0.25, 0.25]).unwrap();
        assert_eq!(gap.row_value, 1.625);
        assert_eq!(gap.col_value, 1.875);
        assert_eq!(gap.row_gain, 0.125);
        assert_eq!(gap.col_gain, 1.125);
        assert_eq!(gap.nash_conv, 1.25);
    }

    #[test]
    fn nash_gap_rejects_bad_distributions_and_payoffs() {
        let a = [vec![1., 0.]];
        for y in [[-0.1, 1.1], [0.2, 0.2], [f64::NAN, 1.]] {
            assert_eq!(
                verify_nash_equilibrium(&a, &a, &[1.], &y),
                Err(Error::InvalidStrategy)
            );
        }
        assert_eq!(
            verify_nash_equilibrium(&a, &a, &[1.], &[1.]),
            Err(Error::InvalidSize)
        );
        assert_eq!(lemke_howson(&a, &[vec![0.]], 0), Err(Error::InvalidSize));
        assert_eq!(lemke_howson(&a, &a, 3), Err(Error::InvalidSize));
        assert_eq!(
            lemke_howson(&a, &[vec![0., f64::INFINITY]], 0),
            Err(Error::InvalidPayoff)
        );
    }

    #[test]
    fn lemke_howson_recovers_unequal_mixes_from_every_label() {
        let a = [vec![3., -2.], vec![-1., 1.]];
        let b = [vec![-2., 1.], vec![3., -1.]];
        for label in 0..4 {
            let eq = lemke_howson(&a, &b, label).unwrap();
            close(eq.row[0], 4. / 7., 1e-14);
            close(eq.col[0], 3. / 7., 1e-14);
            assert!(eq.gap.nash_conv < 1e-14);
            assert!(eq.pivots >= 4);
        }
        assert_eq!(lemke_howson_all(&a, &b).unwrap().len(), 1);
    }

    #[test]
    fn lemke_howson_enumerates_both_coordination_endpoints() {
        let a = [vec![2., 0.], vec![0., 1.]];
        let b = [vec![1., 0.], vec![0., 2.]];
        let equilibria = lemke_howson_all(&a, &b).unwrap();
        assert_eq!(equilibria.len(), 2);
        for i in 0..2 {
            assert!(equilibria.iter().any(|e| e.row[i] == 1. && e.col[i] == 1.));
        }
    }

    #[test]
    fn lemke_howson_negative_rectangular_game() {
        let a = [vec![-2., -4., -1.], vec![-3., -7., -5.]];
        let b = [vec![-10., -2., -7.], vec![-13., -11., -12.]];
        let eq = lemke_howson_all(&a, &b).unwrap();
        assert_eq!(eq.len(), 1);
        assert_eq!(eq[0].row, [1., 0.]);
        assert_eq!(eq[0].col, [0., 1., 0.]);
        assert_eq!(eq[0].gap.row_value, -4.);
        assert_eq!(eq[0].gap.col_value, -2.);
    }

    #[test]
    fn lemke_howson_lexicographic_degenerate_matching_pennies() {
        let a = [vec![1., -1.], vec![-1., 1.], vec![1., -1.]];
        let b = [vec![-1., 1.], vec![1., -1.], vec![-1., 1.]];
        for label in 0..5 {
            let eq = lemke_howson(&a, &b, label).unwrap();
            close(eq.row[1], 0.5, 1e-14);
            close(eq.col[0], 0.5, 1e-14);
            assert!(eq.gap.nash_conv < 1e-14);
        }
    }

    #[test]
    fn lemke_howson_degenerate_zero_length_pivots() {
        // Repeated ties along the path from label 5 produce small positive
        // roundoff in tableau entries that are zero in exact arithmetic.
        let a = [vec![0., 1., 2.], vec![1., 0., 2.], vec![0., 1., 1.]];
        let b = [vec![1., 2., 0.], vec![1., 1., 0.], vec![1., 0., 1.]];
        let eq = lemke_howson(&a, &b, 5).unwrap();
        assert!(eq.gap.nash_conv < 1e-14);
        close(eq.row[1], 1., 1e-14);
        close(eq.col[0], 0.5, 1e-14);
    }

    #[test]
    fn lemke_howson_all_constraints_tied() {
        let a = vec![vec![0.; 3]; 4];
        for label in 0..7 {
            let eq = lemke_howson(&a, &a, label).unwrap();
            simplex(&eq.row, 4).unwrap();
            simplex(&eq.col, 3).unwrap();
            assert_eq!(eq.gap.nash_conv, 0.);
        }
    }

    #[test]
    fn lemke_howson_fully_mixed_rps() {
        let a = rps();
        let b: Matrix = a.iter().map(|r| r.iter().map(|v| -v).collect()).collect();
        let equilibria = lemke_howson_all(&a, &b).unwrap();
        assert_eq!(equilibria.len(), 1);
        for &v in equilibria[0].row.iter().chain(&equilibria[0].col) {
            close(v, 1. / 3., 1e-14);
        }
    }

    #[test]
    fn replicator_rk4_matches_nonlinear_separable_solution() {
        // x' = x²(1−x) integrates to log(x/(1−x)) − 1/x = t − 2.
        let a = [vec![1., 0.], vec![0., 0.]];
        let trajectory =
            replicator_dynamics(&a, &[0.5, 0.5], ReplicatorMethod::Rk4, 0.01, 100).unwrap();
        assert_eq!(trajectory.len(), 101);
        for (i, state) in trajectory.iter().enumerate() {
            simplex(state, 2).unwrap();
            let x = state[0];
            close((x / (1. - x)).ln() - 1. / x, i as f64 / 100. - 2., 1e-10);
        }
    }

    #[test]
    fn replicator_multiplicative_weights_obeys_odds_update() {
        let a = [vec![1., 0.], vec![0., 0.]];
        let path = replicator_dynamics(
            &a,
            &[0.25, 0.75],
            ReplicatorMethod::MultiplicativeWeights,
            4.,
            2,
        )
        .unwrap();
        for states in path.windows(2) {
            let x = &states[0];
            let y = &states[1];
            close((y[0] / y[1]).ln() - (x[0] / x[1]).ln(), 4. * x[0], 1e-14);
        }
    }

    #[test]
    fn replicator_preserves_support_and_uniform_rps() {
        let a = [vec![1.; 3], vec![0.; 3], vec![1000.; 3]];
        for method in [
            ReplicatorMethod::Rk4,
            ReplicatorMethod::MultiplicativeWeights,
        ] {
            let path = replicator_dynamics(&a, &[0.3, 0.7, 0.], method, 1000., 2).unwrap();
            assert_eq!(path[2], [1., 0., 0.]);
            let cycle = replicator_dynamics(&rps(), &[1. / 3.; 3], method, 0.05, 100).unwrap();
            assert!(cycle.iter().all(|x| x == &cycle[0]));
        }
    }

    #[test]
    fn replicator_rejects_invalid_steps_and_shapes() {
        let method = ReplicatorMethod::Rk4;
        for h in [0., -1., f64::NAN, f64::INFINITY] {
            assert_eq!(
                replicator_dynamics(&[vec![1.]], &[1.], method, h, 1),
                Err(Error::InvalidConfig)
            );
        }
        assert_eq!(
            replicator_dynamics(&[vec![1., 0.]], &[1.], method, 0.1, 1),
            Err(Error::InvalidSize)
        );
    }

    fn cfr_matching_game() -> (Matrix, Matrix) {
        (
            vec![vec![2., -1.], vec![-1., 1.]],
            vec![vec![-2., 1.], vec![1., -1.]],
        )
    }

    #[test]
    fn cfr_plus_clips_while_linear_retains_signed_regrets() {
        let (a, b) = cfr_matching_game();
        let mut cfg = CfrConfig {
            iterations: 2,
            ..Default::default()
        };
        // First pass gives row regrets (1/4, -1/4), the second adds
        // (0, 2) before weighting. Row plays action zero with probability
        // 1 then 1/9 under CFR+, versus 1 then 1/16 under linear CFR.
        close(
            normal_form_cfr(&a, &b, cfg).unwrap().strategy[0][0],
            11. / 27.,
            1e-14,
        );
        cfg.variant = CfrVariant::Linear;
        close(
            normal_form_cfr(&a, &b, cfg).unwrap().strategy[0][0],
            3. / 8.,
            1e-14,
        );
    }

    #[test]
    fn cfr_uniform_and_linear_strategy_averages_differ() {
        let a = vec![vec![-1., 0., 0.]];
        let b = vec![vec![1., 0., 0.]];
        let mut cfg = CfrConfig {
            iterations: 4,
            trace_every: 3,
            ..Default::default()
        };
        let linear = normal_form_cfr(&a, &b, cfg).unwrap();
        cfg.averaging = Averaging::Uniform;
        let uniform = normal_form_cfr(&a, &b, cfg).unwrap();
        assert_eq!(linear.trace.len(), 2);
        assert_eq!(linear.trace[0].iteration, 3);
        assert_eq!(linear.trace[1].iteration, 4);
        close(linear.strategy[1][1], 1. / 30., 1e-15);
        close(uniform.strategy[1][1], 1. / 12., 1e-15);
    }

    #[test]
    fn cfr_tracks_nonuniform_equilibrium_with_independent_gap_check() {
        let (a, b) = cfr_matching_game();
        for variant in [CfrVariant::Plus, CfrVariant::Linear] {
            let cfg = CfrConfig {
                variant,
                iterations: 5000,
                trace_every: 50,
                ..Default::default()
            };
            let result = normal_form_cfr(&a, &b, cfg).unwrap();
            let gap =
                verify_nash_equilibrium(&a, &b, &result.strategy[0], &result.strategy[1]).unwrap();
            close(
                gap.nash_conv,
                result.trace.last().unwrap().gap.nash_conv,
                1e-14,
            );
            assert!(gap.nash_conv < 1e-3);
            assert!(gap.nash_conv < 0.1 * result.trace[0].gap.nash_conv);
            close(gap.row_value, 0.2, 1e-6);
            for policy in result.strategy {
                close(policy[0], 0.4, 5e-4);
            }
        }
    }

    #[test]
    fn cfr_rps_fixed_point_and_uniform_zero_regret_fallback() {
        let a = rps();
        let b: Matrix = a
            .iter()
            .map(|row| row.iter().map(|x| -x).collect())
            .collect();
        let cfg = CfrConfig {
            iterations: 5,
            trace_every: 1,
            ..Default::default()
        };
        let result = normal_form_cfr(&a, &b, cfg).unwrap();
        assert!(result.trace.iter().all(|s| s.gap.nash_conv == 0.));
        assert_eq!(result.strategy, vec![vec![1. / 3.; 3]; 2]);
    }

    #[test]
    fn cfr_checks_inputs_and_iteration_schedule() {
        let (a, b) = cfr_matching_game();
        let cfg = CfrConfig::default();
        assert_eq!(normal_form_cfr(&a, &b[..1], cfg), Err(Error::InvalidSize));
        for bad in [
            CfrConfig {
                iterations: 0,
                ..cfg
            },
            CfrConfig {
                trace_every: 0,
                ..cfg
            },
        ] {
            assert_eq!(normal_form_cfr(&a, &b, bad), Err(Error::InvalidConfig));
        }
    }

    #[test]
    fn extensive_best_response_cannot_observe_a_hidden_chance_outcome() {
        let guess = |v: f64| GameTree::Decision {
            player: 0,
            info_set: 0,
            actions: vec![GameTree::Terminal([v, -v]), GameTree::Terminal([-v, v])],
        };
        let tree = GameTree::Chance(vec![(0.75, guess(1.)), (0.25, guess(-1.))]);
        let gap = verify_extensive_equilibrium(&tree, &[vec![0.5, 0.5]]).unwrap();
        close(gap.row_value, 0., 0.);
        close(gap.row_gain, 0.5, 0.);
        close(gap.col_gain, 0., 0.);
        let result = extensive_form_cfr(
            &tree,
            CfrConfig {
                iterations: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.strategy, vec![vec![1., 0.]]);
    }

    #[test]
    fn extensive_best_response_can_reach_an_unplayed_subtree() {
        let tree = GameTree::Decision {
            player: 0,
            info_set: 1,
            actions: vec![
                GameTree::Terminal([1., 0.]),
                GameTree::Decision {
                    player: 0,
                    info_set: 0,
                    actions: vec![GameTree::Terminal([0., 0.]), GameTree::Terminal([4., 1.])],
                },
            ],
        };
        let gap = verify_extensive_equilibrium(&tree, &[vec![1., 0.], vec![1., 0.]]).unwrap();
        close(gap.row_gain, 3., 0.);
    }

    #[test]
    fn extensive_cfr_rejects_imperfect_recall_and_malformed_nodes() {
        let leaf = GameTree::Terminal([0., 0.]);
        let forget = GameTree::Decision {
            player: 0,
            info_set: 1,
            actions: vec![leaf.clone()],
        };
        let trees = [
            GameTree::Decision {
                player: 0,
                info_set: 0,
                actions: vec![forget.clone(), forget.clone()],
            },
            forget, // missing information set 0
            GameTree::Decision {
                player: 2,
                info_set: 0,
                actions: vec![leaf.clone()],
            },
            GameTree::Decision {
                player: 0,
                info_set: 0,
                actions: vec![],
            },
            GameTree::Chance(vec![(0.8, leaf)]),
            GameTree::Chance(vec![]),
        ];
        for tree in trees {
            assert_eq!(
                extensive_form_cfr(&tree, CfrConfig::default()),
                Err(Error::InvalidTree)
            );
        }
    }

    #[test]
    fn kuhn_closed_form_equilibria_pass_sequence_best_response() {
        for bluff in [0., 1. / 6., 1. / 3.] {
            let policy: Matrix = [
                bluff,
                0.,
                3. * bluff,
                0.,
                bluff + 1. / 3.,
                1.,
                1. / 3.,
                0.,
                1.,
                0.,
                1. / 3.,
                1.,
            ]
            .into_iter()
            .map(|p| vec![1. - p, p])
            .collect();
            let gap = verify_extensive_equilibrium(&kuhn_poker(), &policy).unwrap();
            close(gap.row_value, -1. / 18., 1e-14);
            close(gap.col_value, 1. / 18., 1e-14);
            close(gap.nash_conv, 0., 1e-14);
        }
    }

    fn check_kuhn_convergence(variant: CfrVariant) {
        let tree = kuhn_poker();
        let config = CfrConfig {
            variant,
            iterations: 5000,
            trace_every: 100,
            ..Default::default()
        };
        let result = extensive_form_cfr(&tree, config).unwrap();
        let gap = verify_extensive_equilibrium(&tree, &result.strategy).unwrap();
        assert_eq!(gap, result.trace.last().unwrap().gap);
        close(gap.row_value, -1. / 18., 1e-6);
        assert!(gap.exploitability() < 1e-3, "{gap:?}");
        assert!(gap.nash_conv < 1e-3, "{gap:?}");
        assert!(gap.nash_conv < result.trace[0].gap.nash_conv);
    }

    #[test]
    fn kuhn_cfr_plus_converges() {
        check_kuhn_convergence(CfrVariant::Plus);
    }

    #[test]
    fn kuhn_linear_cfr_converges() {
        check_kuhn_convergence(CfrVariant::Linear);
    }

    #[test]
    fn nash_averaging_solves_nonuniform_full_support_game() {
        let a = vec![vec![0., 1., -4.], vec![-1., 0., 2.], vec![4., -2., 0.]];
        let sol = nash_averaging(&a).unwrap();
        for (i, p) in [2. / 7., 4. / 7., 1. / 7.].iter().enumerate() {
            close(sol.strategy[i], *p, 1e-13);
            close(sol.ratings[i], 0., 1e-13);
        }
        // All three winning pairs contribute 8/49 each.
        close(sol.effective_diversity, 24. / 49., 1e-13);
    }

    #[test]
    fn entropy_maximizes_over_all_equilibria_in_a_flat_game() {
        let sol = nash_averaging(&vec![vec![0.; 6]; 6]).unwrap();
        assert_eq!(sol.strategy, [1. / 6.; 6]);
        close(sol.entropy, 6_f64.ln(), 1e-14);
        assert_eq!(sol.effective_diversity, 0.);
    }

    #[test]
    fn rates_are_centered_and_non_complementary_scores_rejected() {
        let mut rates: Matrix = rps()
            .iter()
            .map(|r| r.iter().map(|v| (v + 1.) / 2.).collect())
            .collect();
        close(effective_diversity(&rates).unwrap(), 1. / 6., 1e-14);
        rates[0][1] = 0.9;
        assert_eq!(nash_averaging(&rates), Err(Error::InvalidPayoff));
        assert_eq!(nash_averaging(&[vec![1.]]), Err(Error::InvalidPayoff));
        assert_eq!(
            nash_averaging(&[vec![0., 0.], vec![1., 0.]]),
            Err(Error::InvalidPayoff)
        );
        assert_eq!(verify_clone_invariance(&rps(), 3), Err(Error::InvalidSize));
    }

    #[test]
    fn inactive_strategy_can_bind_at_entropy_optimum() {
        // Feasible strategies are (p,1-p,0) with p ≤ 1/4. The uniform
        // distribution on the two feasible actions violates the third row.
        let a = vec![vec![0., 0., -3.], vec![0., 0., 1.], vec![3., -1., 0.]];
        let sol = nash_averaging(&a).unwrap();
        close(sol.strategy[0], 0.25, 1e-13);
        close(sol.strategy[1], 0.75, 1e-13);
        assert_eq!(sol.strategy[2], 0.);
        close(sol.ratings[2], 0., 1e-13);
    }

    #[test]
    fn entropy_on_product_of_cycles_uses_exponentiated_block_entropies() {
        // Mix a nonuniform RPS equilibrium with an isolated neutral agent.
        let a = vec![
            vec![0., 1., -4., 0.],
            vec![-1., 0., 2., 0.],
            vec![4., -2., 0., 0.],
            vec![0.; 4],
        ];
        let sol = nash_averaging(&a).unwrap();
        let h = -[2_f64 / 7., 4. / 7., 1. / 7.]
            .iter()
            .map(|p| p * p.ln())
            .sum::<f64>();
        close(sol.strategy[3], 1. / (1. + h.exp()), 1e-13);
        close(sol.entropy, h.exp().ln_1p(), 1e-13);
    }

    #[test]
    fn rectified_diversity_separates_cycles_and_dominance() {
        let cycle = nash_averaging(&cycle_and_outsider(1.)).unwrap();
        close(cycle.effective_diversity, 1. / 3., 1e-14);
        close(cycle.ratings[3], -4., 1e-14);
        let dominant = nash_averaging(&cycle_and_outsider(-1.)).unwrap();
        assert_eq!(dominant.strategy, [0., 0., 0., 1.]);
        assert_eq!(dominant.effective_diversity, 0.);
    }

    #[test]
    fn cloning_rps_preserves_nash_and_inflates_uniform_average() {
        let report = verify_clone_invariance(&rps(), 0).unwrap();
        assert!(report.invariant(1e-13));
        close(report.label_rating_error, 0., 1e-13);
        close(report.label_diversity_error, 0., 1e-13);
        assert_eq!(report.uniform_rating_changes, [0., -0.25, 0.25]);
    }

    #[test]
    fn cloning_can_change_label_entropy_ratings_on_a_nash_face() {
        // Actions 0,1 tie but beat 2 by different margins.
        let a = vec![vec![0., 0., 1.], vec![0., 0., 2.], vec![-1., -2., 0.]];
        let report = verify_clone_invariance(&a, 0).unwrap();
        assert!(report.invariant(1e-13));
        close(report.label_rating_error, 1. / 6., 1e-13);
    }

    #[test]
    fn quotient_entropy_preserves_diversity_even_on_a_nash_face() {
        let mut a = rps();
        for row in &mut a {
            row.push(0.);
        }
        a.push(vec![0.; 4]);
        let report = verify_clone_invariance(&a, 3).unwrap();
        assert!(report.invariant(1e-13));
        close(report.label_diversity_error, 3. / 16. - 3. / 25., 1e-13);
        for row in &mut a {
            row.push(0.);
        }
        a.push(vec![0.; 5]);
        let sol = clone_invariant_nash_averaging(&a).unwrap();
        assert_eq!(sol.strategy, [0.25, 0.25, 0.25, 0.125, 0.125]);
        close(sol.effective_diversity, 3. / 16., 1e-14);
        assert!(verify_clone_invariance(&a, 3).unwrap().invariant(1e-13));
    }

    #[test]
    fn nash_averaging_checks_larger_skew_games_against_both_best_responses() {
        let mut seed = 47_u64;
        for n in 5..=20 {
            for _ in 0..15 {
                let mut a = vec![vec![0.; n]; n];
                for i in 0..n {
                    for j in 0..i {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        a[i][j] = ((seed >> 32) % 17) as f64 - 8.;
                        a[j][i] = -a[i][j];
                    }
                }
                let sol = nash_averaging(&a).unwrap_or_else(|e| panic!("{a:?}: {e}"));
                let b: Matrix = a.iter().map(|r| r.iter().map(|v| -v).collect()).collect();
                let gap = verify_nash_equilibrium(&a, &b, &sol.strategy, &sol.strategy).unwrap();
                assert!(gap.nash_conv < 1e-10);
            }
        }
    }

    #[test]
    fn exhaustive_four_action_sign_games_satisfy_nash_conditions() {
        // Every orientation including ties, 3^6 games.
        for mut code in 0..729 {
            let mut a = vec![vec![0.; 4]; 4];
            for i in 0..4 {
                for j in 0..i {
                    a[i][j] = (code % 3) as f64 - 1.;
                    a[j][i] = -a[i][j];
                    code /= 3;
                }
            }
            let sol = nash_averaging(&a).unwrap_or_else(|e| panic!("{a:?}: {e}"));
            simplex(&sol.strategy, 4).unwrap();
            assert!(sol.ratings.iter().all(|v| *v <= 1e-11));
            close(dot(&sol.ratings, &sol.strategy), 0., 1e-13);
        }
    }

    #[test]
    fn jacobi_recovers_tridiagonal_spectrum_and_trace() {
        let k = vec![vec![2., 1., 0.], vec![1., 2., 1.], vec![0., 1., 2.]];
        let values = vendi_eigenvalues(&k).unwrap();
        let s = 2_f64.sqrt();
        for (&v, raw) in values.iter().zip([2. + s, 2., 2. - s]) {
            close(v, raw / 6., 1e-14);
        }
        close(values.iter().sum(), 1., 1e-15);
        close(vendi_score(&k, 2.).unwrap(), 36. / 16., 1e-13);
    }

    #[test]
    fn cosine_of_payoff_profiles_measures_effective_rank() {
        let k = cosine_kernel(&rps()).unwrap();
        close(k[0][1], -0.5, 1e-15);
        for q in [0.01, 0.5, 1., 2., 1000., f64::INFINITY] {
            close(vendi_score(&k, q).unwrap(), 2., 1e-13);
        }
    }

    #[test]
    fn vendi_clone_and_orthogonal_bounds_all_orders() {
        let clones = vec![vec![1.; 6]; 6];
        let mut orthogonal = vec![vec![0.; 6]; 6];
        for (i, row) in orthogonal.iter_mut().enumerate() {
            row[i] = 1.;
        }
        for q in [0.01, 0.5, 1., 1.5, 2., f64::MAX, f64::INFINITY] {
            close(vendi_score(&clones, q).unwrap(), 1., 1e-14);
            close(vendi_score(&orthogonal, q).unwrap(), 6., 1e-13);
        }
    }

    #[test]
    fn vendi_decreases_with_order_for_nonuniform_spectrum() {
        let k = vec![vec![3., 0.], vec![0., 1.]];
        let mut previous = 2.;
        for q in [0.1, 0.5, 1., 2., 20., f64::INFINITY] {
            let score = vendi_score(&k, q).unwrap();
            assert!(1. < score && score < previous);
            previous = score;
        }
        close(previous, 4. / 3., 1e-15);
        close(vendi_score(&k, f64::MAX).unwrap(), previous, 1e-14);
        close(vendi_score(&k, 2.).unwrap(), 1.6, 1e-14);
    }

    #[test]
    fn vendi_shannon_limit_is_continuous() {
        let k = vec![vec![3., 0.], vec![0., 1.]];
        let expected = 4. / 3_f64.powf(0.75);
        for q in [1. - f64::EPSILON, 1., 1. + f64::EPSILON] {
            close(vendi_score(&k, q).unwrap(), expected, 1e-14);
        }
    }

    #[test]
    fn vendi_is_scale_invariant_even_when_trace_overflows() {
        for scale in [f64::from_bits(1), 1., f64::MAX] {
            let k = vec![vec![scale, scale], vec![scale, scale]];
            assert_eq!(vendi_eigenvalues(&k).unwrap(), [1., 0.]);
        }
        let k = vec![vec![1., 0.], vec![0., 1e-40]];
        close(vendi_eigenvalues(&k).unwrap()[1], 1e-40, 1e-54);
    }

    #[test]
    fn kernels_preserve_scale_and_distances() {
        let profiles = vec![vec![f64::MAX], vec![-f64::MAX], vec![1e-320]];
        let k = cosine_kernel(&profiles).unwrap();
        assert_eq!(k[0], [1., -1., 1.]);
        let gaussian = rbf_kernel(&profiles, f64::MAX).unwrap();
        close(gaussian[0][1], (-2_f64).exp(), 1e-15);
        let triangle = rbf_kernel(&[vec![0., 0.], vec![3., 4.], vec![3., 4.]], 5.).unwrap();
        close(triangle[0][1], (-0.5_f64).exp(), 1e-15);
        assert_eq!(triangle[1], triangle[2]);
    }

    #[test]
    fn invalid_kernel_inputs_and_orders_are_rejected() {
        assert!(cosine_kernel(&[vec![0., 0.]]).is_err());
        assert!(cosine_kernel(&[vec![1.], vec![1., 2.]]).is_err());
        assert!(rbf_kernel(&[vec![f64::NAN]], 1.).is_err());
        for q in [0., -1., f64::NEG_INFINITY, f64::NAN] {
            assert!(vendi_score(&[vec![1.]], q).is_err());
            assert!(rbf_kernel(&[vec![1.]], q).is_err());
        }
        assert!(vendi_eigenvalues(&[vec![0.]]).is_err());
    }

    #[test]
    fn factorizations_reject_asymmetry_and_indefinite_kernels() {
        // The last matrix passes every 2 × 2 principal-minor check.
        for k in [
            vec![vec![1., 1.], vec![0., 1.]],
            vec![vec![1., 2.], vec![2., 1.]],
            vec![vec![0., 1.], vec![1., 0.]],
            vec![
                vec![1., -0.8, -0.8],
                vec![-0.8, 1., -0.8],
                vec![-0.8, -0.8, 1.],
            ],
        ] {
            assert_eq!(vendi_eigenvalues(&k), Err(Error::InvalidKernel));
            assert_eq!(dpp_log_det(&k, &[0]), Err(Error::InvalidKernel));
            assert_eq!(greedy_dpp(&k, 1), Err(Error::InvalidKernel));
        }
    }

    #[test]
    fn dpp_partition_function_equals_sum_of_all_principal_minors() {
        let k = vec![vec![2., 1., 0.], vec![1., 2., 1.], vec![0., 1., 2.]];
        let mut total = 0.;
        for mask in 0..8 {
            let ids: Vec<_> = (0..3).filter(|i| mask & (1 << i) != 0).collect();
            total += dpp_log_det(&k, &ids).unwrap().exp();
        }
        close(dpp_log_det(&k, &[2, 1, 0]).unwrap(), 4_f64.ln(), 1e-14);
        close(total, 21., 1e-13);
        close(dpp_log_normalizer(&k).unwrap(), total.ln(), 1e-14);
    }

    #[test]
    fn dpp_greedy_pivots_by_residual_volume() {
        // Quality alone would pick both collinear high-quality agents.
        let k = vec![vec![4., 6., 0.], vec![6., 9., 0.], vec![0., 0., 2.]];
        assert_eq!(greedy_dpp(&k, 2).unwrap(), [1, 2]);
        close(dpp_log_det(&k, &[1, 2]).unwrap(), 18_f64.ln(), 1e-14);
        assert_eq!(dpp_log_det(&k, &[0, 1]).unwrap(), f64::NEG_INFINITY);
        assert_eq!(greedy_dpp(&k, 3).unwrap(), [1, 2, 0]);
    }

    #[test]
    fn dpp_zero_kernel_and_empty_roster() {
        let k = vec![vec![0.; 3]; 3];
        assert_eq!(dpp_log_normalizer(&k).unwrap(), 0.);
        assert_eq!(dpp_log_det(&k, &[]).unwrap(), 0.);
        assert_eq!(dpp_log_det(&k, &[1]).unwrap(), f64::NEG_INFINITY);
        assert!(greedy_dpp(&k, 0).unwrap().is_empty());
        assert_eq!(greedy_dpp(&k, 2).unwrap(), [0, 1]);
        assert!(greedy_dpp(&k, 4).is_err());
        assert!(dpp_log_det(&k, &[0, 0]).is_err());
        assert!(dpp_log_det(&k, &[3]).is_err());
    }

    #[test]
    fn dpp_log_space_handles_extreme_quality() {
        let k = vec![vec![1e250, 0.], vec![0., 1e-250]];
        close(dpp_log_det(&k, &[1, 0]).unwrap(), 0., 1e-12);
        close(dpp_log_normalizer(&k).unwrap(), 1e250_f64.ln(), 1e-12);
        let huge_clones = vec![vec![f64::MAX; 2]; 2];
        close(
            dpp_log_normalizer(&huge_clones).unwrap(),
            f64::MAX.ln() + 2_f64.ln(),
            1e-12,
        );
    }
}
