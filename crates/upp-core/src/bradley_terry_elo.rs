// SPDX-License-Identifier: Apache-2.0
//! Offline Bradley–Terry ratings and HodgeRank for models indexed by 0..n.
//!
//! The Bayesian prior adds lambda virtual draws per unordered pair, including
//! unobserved pairs. Its log density per difference d is -lambda log(2 cosh(d/2)),
//! locally quadratic with curvature lambda/4 at zero. On the centered subspace
//! any unbounded sequence has an unbounded range, so the objective tends to
//! minus infinity. The information is a complete Laplacian with strictly
//! positive weights, hence strictly positive definite there. The maximum exists
//! and is unique. Cross-component comparisons are supported only by the prior.
//!
//! Hunter MM proof. Write s_i = exp(theta_i), W_i for total fractional wins.
//! For each pair with total t, minorize -t log(s_i+s_j) by its tangent in
//! s_i+s_j at the old sum (convexity). Up to constants the resulting lower
//! bound is sum_i W_i log(s_i) - D_i s_i, D_i = sum_j t_ij/(old_i+old_j).
//! Its maximum is W_i/D_i. Thus L(new) >= Q(new|old) >= Q(old|old) = L(old).
//! Rescaling leaves L unchanged. A Newton acceleration is accepted only if it
//! improves on this MM step. All dense matrices use model index order.

use std::fmt;

pub(crate) const SCALE: f64 = 400.0 / std::f64::consts::LN_10;
pub(crate) const Z95: f64 = 1.959_963_984_540_054;
pub(crate) const TOL: f64 = 1e-11;
type Matrix = Vec<Vec<f64>>;

/// (model_a, model_b, wins_a, wins_b, draws). Repeated pairs are pooled.
pub type Match = (usize, usize, f64, f64, f64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidSize,
    InvalidPrior,
    InvalidMatch,
    NumericalLimit,
    NoConvergence,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSize => "expected at least one model and a representable dense matrix",
            Self::InvalidPrior => "lambda must be finite and positive",
            Self::InvalidMatch => "invalid model indices or match counts",
            Self::NumericalLimit => "tournament exceeds floating-point precision or range",
            Self::NoConvergence => "MM iteration limit reached",
        })
    }
}
impl std::error::Error for Error {}

#[derive(Debug, Clone)]
pub struct Rating {
    pub theta: f64,
    pub theta_se: f64,
    pub elo: f64,
    pub elo_se: f64,
    pub elo_ci95: (f64, f64),
}

#[derive(Debug, Clone)]
pub struct Fit {
    pub ratings: Vec<Rating>,
    /// Full regularized negative Hessian, null along the constant vector.
    pub information: Matrix,
    /// Inverse on the zero-sum subspace, in log-strength units.
    pub covariance: Matrix,
    pub iterations: usize,
    pub max_delta: f64,
    /// Initial likelihood followed by each accepted regularized log-likelihood.
    pub log_likelihood: Vec<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct Prediction {
    pub probability: f64,
    pub log_odds_se: f64,
    pub ci95: (f64, f64),
}

impl Fit {
    /// Wald interval for the contrast, transformed through the logistic link.
    pub fn predict(&self, a: usize, b: usize) -> Result<Prediction, Error> {
        if a == b || a >= self.ratings.len() || b >= self.ratings.len() {
            return Err(Error::InvalidMatch);
        }
        let d = self.ratings[a].theta - self.ratings[b].theta;
        let c = &self.covariance;
        let se = positive(c[a][a] + c[b][b] - 2.0 * c[a][b])?.sqrt();
        Ok(Prediction {
            probability: logistic(d),
            log_odds_se: se,
            ci95: (logistic(d - Z95 * se), logistic(d + Z95 * se)),
        })
    }
}

fn positive(x: f64) -> Result<f64, Error> {
    if x.is_finite() && x > 0.0 {
        Ok(x)
    } else {
        Err(Error::NumericalLimit)
    }
}

fn logistic(d: f64) -> f64 {
    1.0 / (1.0 + (-d).exp())
}

pub(crate) fn center(v: &mut [f64]) {
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    for x in v {
        *x -= mean;
    }
}

fn pool(n: usize, games: &[Match]) -> Result<Matrix, Error> {
    if n == 0 || n.saturating_mul(n) > isize::MAX as usize / 8 {
        return Err(Error::InvalidSize);
    }
    let mut w = vec![vec![0.0; n]; n];
    for &(a, b, x, y, z) in games {
        if a >= n || b >= n || a == b || [x, y, z].iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err(Error::InvalidMatch);
        }
        w[a][b] += x + z * 0.5;
        w[b][a] += y + z * 0.5;
        if !(w[a][b] + w[b][a]).is_finite() {
            return Err(Error::NumericalLimit);
        }
    }
    Ok(w)
}

pub(crate) fn add_edge(h: &mut Matrix, i: usize, j: usize, weight: f64) {
    h[i][i] += weight;
    h[j][j] += weight;
    h[i][j] -= weight;
    h[j][i] -= weight;
}

fn dot(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}

// Ground the last vertex of a connected component, factor H_ground = L L',
// then double-center the padded inverse to impose the zero-sum gauge.
fn inverse(h: &Matrix) -> Result<Matrix, Error> {
    centered_inverse(h, 0)
}

/// Optional leading nuisance parameters participate in the solve but
/// only the trailing skill coordinates share a zero-sum constraint.
pub(crate) fn centered_inverse(h: &Matrix, offset: usize) -> Result<Matrix, Error> {
    let n = h.len();
    let mut l = vec![vec![0.0; n]; n];
    for i in 0..n - 1 {
        for j in 0..=i {
            let v = h[i][j] - dot(&l[i][..j], &l[j][..j]);
            l[i][j] = if i == j {
                positive(v)?.sqrt()
            } else {
                v / l[j][j]
            };
        }
    }
    let mut c = vec![vec![0.0; n]; n];
    for (k, col) in c.iter_mut().enumerate().take(n - 1) {
        for i in k..n - 1 {
            col[i] = (f64::from(i == k) - dot(&l[i][..i], &col[..i])) / l[i][i];
        }
        for i in (0..n - 1).rev() {
            let tail: f64 = (i + 1..n - 1).map(|j| l[j][i] * col[j]).sum();
            col[i] = (col[i] - tail) / l[i][i];
        }
        center(&mut col[offset..]);
    }
    for i in 0..n {
        let mean = c[offset..].iter().map(|row| row[i]).sum::<f64>() / (n - offset) as f64;
        for row in &mut c[offset..] {
            row[i] -= mean;
        }
    }
    for i in 0..n {
        for j in 0..i {
            let v = (c[i][j] + c[j][i]) * 0.5;
            c[i][j] = v;
            c[j][i] = v;
        }
    }
    Ok(c)
}

fn likelihood(w: &Matrix, x: &[f64]) -> f64 {
    let mut value = 0.0;
    for i in 0..x.len() {
        for j in 0..i {
            let d = x[i] - x[j];
            value -= w[i][j] * (-d).exp().ln_1p() + w[j][i] * d.exp().ln_1p();
        }
    }
    value
}

// exp(t) - 1 - t, retaining the quadratic term for tiny steps.
pub(crate) fn remainder(t: f64) -> f64 {
    if t.abs() < 1e-4 {
        t * t * (0.5 + t * (1.0 / 6.0 + t * (1.0 / 24.0 + t / 120.0)))
    } else {
        t.exp_m1() - t
    }
}

// Evaluate L(new)-L(old) directly, avoiding subtraction of nearly equal
// tournament totals. Factor exp(p*d) out of q + p exp(d). The linear
// terms inside the remaining log cancel because p*q*d + q*(-p*d) = 0.
fn gain(w: &Matrix, old: &[f64], new: &[f64]) -> f64 {
    let mut sum = 0.0;
    for i in 0..old.len() {
        for j in 0..i {
            let p = logistic(old[i] - old[j]);
            let q = logistic(old[j] - old[i]);
            let d = (new[i] - old[i]) - (new[j] - old[j]);
            let penalty = (p * remainder(q * d) + q * remainder(-p * d)).ln_1p();
            sum += (w[i][j] * q - w[j][i] * p) * d - (w[i][j] + w[j][i]) * penalty;
        }
    }
    sum
}

fn derivatives(w: &Matrix, x: &[f64]) -> (Vec<f64>, Matrix) {
    let n = x.len();
    let mut h = vec![vec![0.0; n]; n];
    let mut g = vec![0.0; n];
    for i in 0..n {
        for j in 0..i {
            let p = logistic(x[i] - x[j]);
            let q = logistic(x[j] - x[i]);
            let score = w[i][j] * q - w[j][i] * p;
            g[i] += score;
            g[j] -= score;
            add_edge(&mut h, i, j, (w[i][j] + w[j][i]) * p * q);
        }
    }
    (g, h)
}

pub(crate) fn delta(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max)
}

fn hunter_step(w: &Matrix, wins: &[f64], x: &[f64]) -> Result<Vec<f64>, Error> {
    let n = x.len();
    let mut next = vec![0.0; n];
    if n > 1 {
        // D_i * old_i = sum_j t_ij p_ij. Work with ratios to avoid
        // exponentiating absolute strengths.
        for i in 0..n {
            let expected: f64 = (0..n)
                .map(|j| (w[i][j] + w[j][i]) * logistic(x[i] - x[j]))
                .sum();
            next[i] = x[i] + positive(wins[i] / expected)?.ln();
        }
        center(&mut next);
    }
    Ok(next)
}

/// Fit fractional outcomes with a strictly positive virtual draw count.
/// Isolated models are included in n. Zero-count rows carry no evidence.
pub fn fit(n: usize, games: &[Match], lambda: f64) -> Result<Fit, Error> {
    if !lambda.is_finite() || lambda <= 0.0 {
        return Err(Error::InvalidPrior);
    }
    let mut w = pool(n, games)?;
    for (i, row) in w.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            if i != j {
                *v = positive(*v + lambda * 0.5)?;
            }
        }
    }
    let wins: Vec<f64> = w.iter().map(|r| r.iter().sum()).collect();
    let mut x = vec![0.0; n];
    let mut ll = likelihood(&w, &x);
    if !ll.is_finite() {
        return Err(Error::NumericalLimit);
    }
    let mut trace = vec![ll];
    for iterations in 1..=10000 {
        let mut next = hunter_step(&w, &wins, &x)?;
        let mut improvement = gain(&w, &x, &next);
        let (g, h) = derivatives(&w, &x);
        let c = inverse(&h)?;
        let mut accelerated: Vec<_> = c.iter().zip(&x).map(|(row, v)| v + dot(row, &g)).collect();
        center(&mut accelerated);
        let candidate = gain(&w, &x, &accelerated);
        if accelerated.iter().all(|v| v.is_finite()) && candidate >= improvement {
            next = accelerated;
            improvement = candidate;
        }
        let mut max_delta = delta(&x, &next);
        if !improvement.is_finite() {
            return Err(Error::NumericalLimit);
        }
        if improvement < 0.0 {
            // At machine precision even a sub-tolerance update may round
            // downhill. Keep the current iterate in that case.
            if max_delta >= TOL {
                return Err(Error::NumericalLimit);
            }
            next.clone_from(&x);
            max_delta = 0.0;
        } else {
            ll += improvement;
        }
        trace.push(ll);
        x = next;
        if max_delta < TOL {
            let (_, information) = derivatives(&w, &x);
            let covariance = inverse(&information)?;
            let mut ratings = Vec::with_capacity(n);
            for (i, &theta) in x.iter().enumerate() {
                let theta_se = if n == 1 {
                    0.0
                } else {
                    positive(covariance[i][i])?.sqrt()
                };
                let elo = 1500.0 + SCALE * theta;
                let elo_se = SCALE * theta_se;
                ratings.push(Rating {
                    theta,
                    theta_se,
                    elo,
                    elo_se,
                    elo_ci95: (elo - Z95 * elo_se, elo + Z95 * elo_se),
                });
            }
            return Ok(Fit {
                ratings,
                information,
                covariance,
                iterations,
                max_delta,
                log_likelihood: trace,
            });
        }
    }
    Err(Error::NoConvergence)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Triangle {
    /// Directed cycle a > b > c > a, starting at its smallest index.
    pub models: [usize; 3],
    pub circulation: f64,
}

#[derive(Debug, Clone)]
pub struct HodgeRank {
    pub potential: Vec<f64>,
    pub gradient: Matrix,
    /// Entire divergence-free residual, including harmonic cycles on sparse graphs.
    pub curl: Matrix,
    pub flow_energy: f64,
    pub gradient_energy: f64,
    pub curl_energy: f64,
    /// Defined as one for a zero flow.
    pub transitivity_ratio: f64,
    pub triangles: Vec<Triangle>,
}

/// Unweighted projection of empirical margins (wins - losses)/games onto
/// potential differences. Only observed edges contribute, once per pair.
/// Acyclic signs alone do not guarantee additive margins. Each connected
/// component is centered independently. Return up to top_k strict cycles
/// by descending circulation, breaking ties lexicographically.
pub fn hodge_rank(n: usize, games: &[Match], top_k: usize) -> Result<HodgeRank, Error> {
    let w = pool(n, games)?;
    let observed = |i: usize, j: usize| w[i][j] + w[j][i] > 0.0;
    let mut y = vec![vec![0.0; n]; n];
    for i in 0..n {
        for j in 0..i {
            if observed(i, j) {
                y[i][j] = (w[i][j] - w[j][i]) / (w[i][j] + w[j][i]);
                y[j][i] = -y[i][j];
            }
        }
    }
    let mut potential = vec![0.0; n];
    let mut seen = vec![false; n];
    for root in 0..n {
        if seen[root] {
            continue;
        }
        let mut vertices = vec![root];
        seen[root] = true;
        let mut k = 0;
        while k < vertices.len() {
            for (j, visited) in seen.iter_mut().enumerate() {
                if !*visited && observed(vertices[k], j) {
                    vertices.push(j);
                    *visited = true;
                }
            }
            k += 1;
        }
        let m = vertices.len();
        let mut lap = vec![vec![0.0; m]; m];
        let mut div = vec![0.0; m];
        for (i, &a) in vertices.iter().enumerate() {
            div[i] = y[a].iter().sum();
            for (j, &b) in vertices[..i].iter().enumerate() {
                if observed(a, b) {
                    add_edge(&mut lap, i, j, 1.0);
                }
            }
        }
        for (&a, row) in vertices.iter().zip(inverse(&lap)?) {
            potential[a] = dot(&row, &div);
        }
    }
    let mut gradient = vec![vec![0.0; n]; n];
    let mut curl = gradient.clone();
    let (mut flow_energy, mut gradient_energy, mut curl_energy) = (0.0, 0.0, 0.0);
    for i in 0..n {
        for j in 0..i {
            if !observed(i, j) {
                continue;
            }
            let g = potential[i] - potential[j];
            // Remove roundoff left by subtracting equal potentials/flows.
            let eps = 16.0
                * f64::EPSILON
                * n as f64
                * (potential[i].abs() + potential[j].abs() + y[i][j].abs());
            let g = if (y[i][j] - g).abs() <= eps {
                y[i][j]
            } else {
                g
            };
            let r = y[i][j] - g;
            gradient[i][j] = g;
            gradient[j][i] = -g;
            curl[i][j] = r;
            curl[j][i] = -r;
            flow_energy += y[i][j].powi(2);
            gradient_energy += g * g;
            curl_energy += r * r;
        }
    }
    let transitivity_ratio = if flow_energy == 0.0 {
        1.0
    } else {
        (gradient_energy / flow_energy).min(1.0)
    };
    let mut triangles = Vec::new();
    if top_k > 0 {
        for a in 0..n {
            for b in a + 1..n {
                if y[a][b] <= 0.0 {
                    continue;
                }
                for c in a + 1..n {
                    if y[b][c] > 0.0 && y[c][a] > 0.0 {
                        triangles.push(Triangle {
                            models: [a, b, c],
                            circulation: y[a][b] + y[b][c] + y[c][a],
                        });
                    }
                }
            }
        }
        triangles.sort_by(|u, v| {
            v.circulation
                .total_cmp(&u.circulation)
                .then(u.models.cmp(&v.models))
        });
        triangles.truncate(top_k);
    }
    Ok(HodgeRank {
        potential,
        gradient,
        curl,
        flow_energy,
        gradient_energy,
        curl_energy,
        transitivity_ratio,
        triangles,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const DUEL: Match = (0, 1, 8.0, 2.0, 2.0);
    const RPS: [Match; 3] = [(0, 1, 1., 0., 0.), (1, 2, 1., 0., 0.), (2, 0, 1., 0., 0.)];

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-10, "{a} != {b}");
    }

    #[test]
    fn monotone_on_100_seeded_graphs() {
        for seed in 1..=100_u64 {
            let mut state = seed;
            let mut draw = || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                (state >> 32) % 11
            };
            let n = 2 + draw() as usize;
            let mut games = vec![];
            for a in 0..n {
                for b in 0..a {
                    if draw() > 4 {
                        games.push((a, b, draw() as f64, draw() as f64, draw() as f64));
                    }
                }
            }
            let f = fit(n, &games, 0.2).unwrap();
            assert!(f.log_likelihood.windows(2).all(|p| p[0] <= p[1]));
            assert!(f.max_delta < 1e-11);
            let mut w = pool(n, &games).unwrap();
            for (i, row) in w.iter_mut().enumerate() {
                for (j, v) in row.iter_mut().enumerate() {
                    if i != j {
                        *v += 0.1;
                    }
                }
            }
            // Check the unaccelerated MM minorizer independently, even
            // when the Newton proposal won every comparison in fit().
            let wins: Vec<f64> = w.iter().map(|r| r.iter().sum()).collect();
            let mut raw = vec![0.0; n];
            for _ in 0..32 {
                let step = hunter_step(&w, &wins, &raw).unwrap();
                assert!(likelihood(&w, &step) + 1e-10 >= likelihood(&w, &raw));
                assert!(gain(&w, &raw, &step) >= -1e-20);
                raw = step;
            }
            let x: Vec<_> = f.ratings.iter().map(|r| r.theta).collect();
            close(*f.log_likelihood.last().unwrap(), likelihood(&w, &x));
            assert!(derivatives(&w, &x).0.iter().all(|v| v.abs() < 1e-9));
        }
    }

    #[test]
    fn synthetic_large_sample_recovery_with_draws() {
        let truth = [-1.5, -0.5, 0.25, 0.75, 1.0];
        let mut games = vec![];
        for i in 0..truth.len() {
            for j in 0..i {
                let p = logistic(truth[i] - truth[j]);
                let count = 1e10;
                let half_draws = count * 0.02;
                games.push((
                    i,
                    j,
                    count * p - half_draws,
                    count * (1. - p) - half_draws,
                    2. * half_draws,
                ));
            }
        }
        let f = fit(5, &games, 0.001).unwrap();
        for (r, t) in f.ratings.iter().zip(truth) {
            close(r.theta, t);
        }
    }

    #[test]
    fn analytic_duel_and_elo_scale() {
        let f = fit(2, &[DUEL], 2.).unwrap();
        let d = 2.5_f64.ln();
        close(f.ratings[0].theta, d / 2.);
        close(f.ratings[1].theta, -d / 2.);
        close(f.ratings[0].elo, 1500. + 200. * 2.5_f64.log10());
        close(f.ratings[0].elo + f.ratings[1].elo, 3000.);
    }

    #[test]
    fn draws_and_reversed_rows_pool() {
        let games = [(1, 0, 2., 4., 0.), (0, 1, 4., 0., 2.)];
        close(
            fit(2, &games, 1.).unwrap().ratings[0].theta,
            fit(2, &[DUEL], 1.).unwrap().ratings[0].theta,
        );
        close(hodge_rank(2, &games, 0).unwrap().gradient[0][1], 0.5);
    }

    #[test]
    fn disconnected_and_isolated() {
        let f = fit(5, &[DUEL, (2, 3, 8., 2., 2.)], 1.).unwrap();
        close(f.ratings[4].theta, 0.);
        close(f.predict(0, 2).unwrap().probability, 0.5);
        for r in f.ratings {
            assert!(r.elo_ci95.0.is_finite() && r.elo_ci95.1.is_finite());
            assert!(r.elo_ci95.0 < r.elo && r.elo_ci95.1 > r.elo);
        }
    }

    #[test]
    fn undefeated_chain_is_finite() {
        let f = fit(3, &[(0, 1, 1000., 0., 0.), (1, 2, 1000., 0., 0.)], 0.01).unwrap();
        assert!(f.ratings.windows(2).all(|p| p[0].elo > p[1].elo));
        close(f.ratings[1].theta, 0.);
    }

    #[test]
    fn prior_only_and_singleton() {
        let f = fit(4, &[], 2.).unwrap();
        for r in f.ratings {
            close(r.elo, 1500.);
            close(r.theta_se.powi(2), 0.375);
        }
        close(fit(1, &[], 1.).unwrap().ratings[0].elo_se, 0.);
    }

    #[test]
    fn analytic_fisher_and_wald_interval() {
        let f = fit(2, &[DUEL], 2.).unwrap();
        let weight = 40. / 14.;
        close(f.information[0][0], weight);
        close(f.information[1][0], -weight);
        close(f.covariance[0][0], 0.25 / weight);
        close(
            f.ratings[0].elo_ci95.1 - f.ratings[0].elo,
            Z95 * SCALE * 0.5 / weight.sqrt(),
        );
        let p = f.predict(0, 1).unwrap();
        close(p.log_odds_se, 1. / weight.sqrt());
        close(p.probability, 10. / 14.);
        close(p.ci95.0, logistic(2.5_f64.ln() - Z95 / weight.sqrt()));
        close(p.ci95.1, 1. - f.predict(1, 0).unwrap().ci95.0);
    }

    #[test]
    fn information_positive_on_contrasts_and_inverse_is_centered() {
        let f = fit(4, &[DUEL, (1, 2, 2., 7., 3.)], 0.3).unwrap();
        for (i, row) in f.information.iter().enumerate() {
            close(row.iter().sum(), 0.);
            close(f.covariance[i].iter().sum(), 0.);
            for (j, col) in f.covariance.iter().enumerate() {
                close(dot(row, col), f64::from(i == j) - 0.25);
                if i != j {
                    assert!(row[j] < 0.);
                }
            }
        }
        let v = [1., -2., 3., -2.];
        assert!(
            f.information
                .iter()
                .zip(v)
                .map(|(r, x)| dot(r, &v) * x)
                .sum::<f64>()
                > 0.
        );
    }

    #[test]
    fn more_data_narrows_ci() {
        let width = |count| {
            let p = fit(2, &[(0, 1, 0., 0., count)], 1.)
                .unwrap()
                .predict(0, 1)
                .unwrap();
            p.ci95.1 - p.ci95.0
        };
        assert!(width(100.) < width(10.));
    }

    #[test]
    fn additive_transitive_flow() {
        let h = hodge_rank(
            3,
            &[(0, 1, 3., 1., 0.), (1, 2, 3., 1., 0.), (0, 2, 1., 0., 0.)],
            5,
        )
        .unwrap();
        assert_eq!(h.curl_energy, 0.);
        assert_eq!(h.transitivity_ratio, 1.);
        assert!(h.triangles.is_empty());
        close(h.potential[0], 0.5);
    }

    #[test]
    fn pure_cycle_witness() {
        let h = hodge_rank(3, &RPS, 1).unwrap();
        assert_eq!(h.gradient_energy, 0.);
        assert_eq!(h.transitivity_ratio, 0.);
        assert_eq!(h.curl_energy, 3.);
        assert_eq!(
            h.triangles,
            vec![Triangle {
                models: [0, 1, 2],
                circulation: 3.
            }]
        );
    }

    #[test]
    fn strongest_triangle_and_reverse_orientation() {
        let mut games = RPS.to_vec();
        games[0].4 = 1.;
        games.extend([(3, 5, 1., 0., 0.), (5, 4, 1., 0., 0.), (4, 3, 1., 0., 0.)]);
        let h = hodge_rank(6, &games, 1).unwrap();
        assert_eq!(h.triangles.len(), 1);
        assert_eq!(h.triangles[0].models, [3, 5, 4]);
    }

    #[test]
    fn sparse_square_has_harmonic_residual() {
        let h = hodge_rank(
            4,
            &[RPS[0], RPS[1], (2, 3, 1., 0., 0.), (3, 0, 1., 0., 0.)],
            4,
        )
        .unwrap();
        assert_eq!(h.curl_energy, 4.);
        assert!(h.triangles.is_empty());
    }

    #[test]
    fn orthogonal_decomposition() {
        let h = hodge_rank(4, &[RPS[0], RPS[1], RPS[2], DUEL, (2, 3, 0., 0., 5.)], 0).unwrap();
        close(h.gradient_energy + h.curl_energy, h.flow_energy);
        assert!(h.transitivity_ratio > 0. && h.transitivity_ratio < 1.);
        for row in h.curl {
            close(row.iter().sum(), 0.);
        }
    }

    #[test]
    fn components_center_independently() {
        let h = hodge_rank(5, &[DUEL, (2, 3, 1., 0., 0.)], 0).unwrap();
        close(h.potential[0] + h.potential[1], 0.);
        close(h.potential[2] + h.potential[3], 0.);
        close(h.potential[4], 0.);
        close(h.gradient[0][2], 0.);
    }

    #[test]
    fn zero_flow_is_consistent() {
        assert_eq!(
            hodge_rank(3, &[(0, 1, 0., 0., 4.)], 2)
                .unwrap()
                .transitivity_ratio,
            1.
        );
    }

    #[test]
    fn invalid_counts_fail_closed() {
        for x in [-1., f64::NAN, f64::INFINITY] {
            for m in [(0, 1, x, 0., 0.), (0, 1, 0., x, 0.), (0, 1, 0., 0., x)] {
                assert_eq!(fit(2, &[m], 1.).unwrap_err(), Error::InvalidMatch);
                assert_eq!(hodge_rank(2, &[m], 0).unwrap_err(), Error::InvalidMatch);
            }
        }
    }

    #[test]
    fn rejects_self_matches_and_bad_indices() {
        for b in [0, 2] {
            assert_eq!(
                fit(2, &[(0, b, 1., 0., 0.)], 1.).unwrap_err(),
                Error::InvalidMatch
            );
            assert!(fit(2, &[], 1.).unwrap().predict(0, b).is_err());
        }
        assert!(fit(0, &[], 1.).is_err());
    }

    #[test]
    fn rejects_bad_prior() {
        for x in [0., -1., f64::NAN, f64::INFINITY] {
            assert_eq!(fit(2, &[], x).unwrap_err(), Error::InvalidPrior);
        }
    }
}
