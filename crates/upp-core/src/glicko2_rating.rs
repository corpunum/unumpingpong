// SPDX-License-Identifier: Apache-2.0
//! Offline Glicko-2 (Glickman, 2013). Model IDs index the initial rating slice.
//! Each supplied period advances time once, including empty periods. ID gaps
//! do not imply additional inactivity. Predictions use pre-period ratings.

use std::{f64::consts::PI, fmt};

pub const SCALE: f64 = 173.7178;
const EPS: f64 = 1e-6;
const MAX_ITER: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rating {
    pub r: f64,
    pub rd: f64,
    pub sigma: f64,
}

impl Default for Rating {
    fn default() -> Self {
        Self {
            r: 1500.,
            rd: 350.,
            sigma: 0.06,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub tau: f64,
    /// Optional upper bound in rating points for inactive players only.
    pub inactive_rd_cap: Option<f64>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tau: 0.5,
            inactive_rd_cap: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRating,
    InvalidConfig,
    InvalidScore,
    InvalidMatch,
    InvalidPeriodOrder,
    NumericalLimit,
    NoConvergence,
    ReplayMismatch,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRating => "ratings must be finite with positive RD and volatility",
            Self::InvalidConfig => "expected tau in [0.2, 1.2] and optional RD cap in (0, 350]",
            Self::InvalidScore => "score must be in [0, 1]",
            Self::InvalidMatch => "expected two distinct known model IDs",
            Self::InvalidPeriodOrder => "period IDs must strictly increase",
            Self::NumericalLimit => "Glicko-2 calculation exceeded floating-point range",
            Self::NoConvergence => "volatility solver reached its iteration limit",
            Self::ReplayMismatch => "recorded tournament differs from replay",
        })
    }
}
impl std::error::Error for Error {}

fn positive(x: f64) -> bool {
    x.is_finite() && x > 0.
}

impl Config {
    fn validate(self) -> Result<(), Error> {
        if !(0.2..=1.2).contains(&self.tau)
            || self
                .inactive_rd_cap
                .is_some_and(|x| !positive(x) || x > 350.)
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

impl Rating {
    fn validate(self) -> Result<(), Error> {
        if !self.r.is_finite() || !positive(self.rd) || !positive(self.sigma) {
            return Err(Error::InvalidRating);
        }
        Ok(())
    }

    fn mu(self) -> f64 {
        (self.r - 1500.) / SCALE
    }
    fn phi(self) -> f64 {
        self.rd / SCALE
    }

    pub fn interval95(self) -> Result<[f64; 2], Error> {
        self.validate()?;
        let bounds = [self.r - 1.96 * self.rd, self.r + 1.96 * self.rd];
        if !bounds.iter().all(|x| x.is_finite()) {
            return Err(Error::NumericalLimit);
        }
        Ok(bounds)
    }
}

fn g(phi: f64) -> f64 {
    1. / (1. + 3. * phi.powi(2) / PI.powi(2)).sqrt()
}

fn logistic(z: f64) -> f64 {
    1. / (1. + (-z).exp())
}

fn log_odds(a: Rating, b: Rating) -> Result<f64, Error> {
    a.validate()?;
    b.validate()?;
    let weight = g(a.phi().hypot(b.phi()));
    let z = weight * (a.mu() - b.mu());
    if !positive(weight) || !z.is_finite() {
        return Err(Error::NumericalLimit);
    }
    Ok(z)
}

/// Symmetric expected score using the sum of independent rating variances.
/// The Glicko-2 update itself uses only the opponent's uncertainty.
pub fn win_prob(a: Rating, b: Rating) -> Result<f64, Error> {
    Ok(logistic(log_odds(a, b)?))
}

// Step 5. Both the backward bracket search and Illinois iteration are bounded.
fn volatility(phi: f64, sigma: f64, v: f64, delta: f64, tau: f64) -> Result<f64, Error> {
    let alpha = sigma.powi(2).ln();
    let base = phi.powi(2) + v;
    let excess = delta.powi(2) - base;
    if !alpha.is_finite() || !excess.is_finite() {
        return Err(Error::NumericalLimit);
    }
    let f = |x: f64| {
        let t = x.exp();
        let y = t * (excess - t) / (2. * (base + t).powi(2)) - (x - alpha) / tau.powi(2);
        if y.is_finite() {
            Ok(y)
        } else {
            Err(Error::NumericalLimit)
        }
    };
    let mut a = alpha;
    let mut b = if excess > 0. {
        excess.ln()
    } else {
        let mut k = 1;
        while f(alpha - k as f64 * tau)? < 0. {
            if k == MAX_ITER {
                return Err(Error::NoConvergence);
            }
            k += 1;
        }
        alpha - k as f64 * tau
    };
    let mut fa = f(a)?;
    let mut fb = f(b)?;
    for _ in 0..MAX_ITER {
        if (b - a).abs() <= EPS || fa == 0. {
            return Ok((a / 2.).exp());
        }
        let c = a + (a - b) * fa / (fb - fa);
        let fc = f(c)?;
        if fc * fb <= 0. {
            a = b;
            fa = fb;
        } else {
            fa /= 2.;
        }
        b = c;
        fb = fc;
    }
    Err(Error::NoConvergence)
}

fn validate_score(score: f64) -> Result<(), Error> {
    if (0.0..=1.0).contains(&score) {
        Ok(())
    } else {
        Err(Error::InvalidScore)
    }
}

/// Update one player against a batch of (pre-period opponent, player score).
pub fn update(player: Rating, games: &[(Rating, f64)], config: Config) -> Result<Rating, Error> {
    config.validate()?;
    player.validate()?;
    let phi = player.phi();
    let next = if games.is_empty() {
        let rd = SCALE * phi.hypot(player.sigma);
        Rating {
            rd: config.inactive_rd_cap.map_or(rd, |cap| rd.min(cap)),
            ..player
        }
    } else {
        let mut information = 0.;
        let mut residual = 0.;
        for &(opponent, score) in games {
            opponent.validate()?;
            validate_score(score)?;
            let weight = g(opponent.phi());
            let z = weight * (player.mu() - opponent.mu());
            let expected = logistic(z);
            // logistic(-z) avoids cancellation in 1 - E for strong favorites.
            let complement = logistic(-z);
            information += weight.powi(2) * expected * complement;
            residual += weight
                * if score == 1. {
                    complement
                } else {
                    score - expected
                };
        }
        let v = 1. / information;
        if !positive(v) {
            return Err(Error::NumericalLimit);
        }
        let sigma = volatility(phi, player.sigma, v, v * residual, config.tau)?;
        let variance = 1. / (1. / (phi.powi(2) + sigma.powi(2)) + information);
        Rating {
            r: 1500. + SCALE * (player.mu() + variance * residual),
            rd: SCALE * variance.sqrt(),
            sigma,
        }
    };
    next.validate().map_err(|_| Error::NumericalLimit)?;
    Ok(next)
}

/// (model A, model B, score for A), with 0.5 for a draw.
pub type Match = (usize, usize, f64);
pub type Period = (u64, Vec<Match>);

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub period_id: u64,
    pub ratings: Vec<Rating>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Calibration {
    pub matches: usize,
    pub brier: f64,
    /// Mean binary cross entropy in nats, with fractional targets for draws.
    pub log_loss: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tournament {
    pub history: Vec<Snapshot>,
    /// None when no matches were played.
    pub calibration: Option<Calibration>,
}

/// Replay chronologically. Sort fixtures before summation for reproducible
/// floating-point results even when a period's input order changes.
pub fn replay(initial: &[Rating], periods: &[Period], config: Config) -> Result<Tournament, Error> {
    config.validate()?;
    for rating in initial {
        rating.validate()?;
    }
    let mut history: Vec<Snapshot> = Vec::with_capacity(periods.len());
    let mut count = 0;
    let mut brier = 0.;
    let mut loss = 0.;
    for (id, matches) in periods {
        if history.last().is_some_and(|p| p.period_id >= *id) {
            return Err(Error::InvalidPeriodOrder);
        }
        let before = history.last().map_or(initial, |p| p.ratings.as_slice());
        let mut fixtures = matches.clone();
        fixtures.sort_unstable_by(|a, b| {
            (a.0, a.1)
                .cmp(&(b.0, b.1))
                .then_with(|| a.2.total_cmp(&b.2))
        });
        let mut games = vec![Vec::new(); before.len()];
        for (a, b, score) in fixtures {
            if a == b || a >= before.len() || b >= before.len() {
                return Err(Error::InvalidMatch);
            }
            validate_score(score)?;
            let z = log_odds(before[a], before[b])?;
            count += 1;
            brier += (logistic(z) - score).powi(2);
            // Softplus form remains finite when probabilities round to 0 or 1.
            loss += (-z.abs()).exp().ln_1p()
                + if z >= 0. {
                    (1. - score) * z
                } else {
                    -score * z
                };
            games[a].push((before[b], score));
            games[b].push((before[a], 1. - score));
        }
        let ratings = before
            .iter()
            .zip(games)
            .map(|(&rating, games)| update(rating, &games, config))
            .collect::<Result<_, _>>()?;
        history.push(Snapshot {
            period_id: *id,
            ratings,
        });
    }
    if !loss.is_finite() {
        return Err(Error::NumericalLimit);
    }
    let calibration = (count > 0).then(|| Calibration {
        matches: count,
        brier: brier / count as f64,
        log_loss: loss / count as f64,
    });
    Ok(Tournament {
        history,
        calibration,
    })
}

/// Verify all period IDs, ratings and calibration against a fresh replay.
pub fn verify_replay(
    initial: &[Rating],
    periods: &[Period],
    config: Config,
    recorded: &Tournament,
) -> Result<(), Error> {
    if replay(initial, periods, config)? == *recorded {
        Ok(())
    } else {
        Err(Error::ReplayMismatch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: Config = Config {
        tau: 0.5,
        inactive_rd_cap: None,
    };
    const PLAYER: Rating = Rating {
        r: 1500.,
        rd: 200.,
        sigma: 0.06,
    };

    fn rating(r: f64, rd: f64) -> Rating {
        Rating { r, rd, ..PLAYER }
    }

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} vs {expected}"
        );
    }

    #[test]
    fn glickman_2013_example() {
        let games = [
            (rating(1400., 30.), 1.),
            (rating(1550., 100.), 0.),
            (rating(1700., 300.), 0.),
        ];
        let next = update(PLAYER, &games, Config::default()).unwrap();
        close(next.r, 1464.06, 0.02);
        close(next.rd, 151.52, 0.02);
        close(next.sigma, 0.05999, 0.00005);
        close(next.sigma, 0.059995984, 1e-8);
    }

    #[test]
    fn inactive_preserves_mean_and_volatility_bits() {
        let p = rating(1234.56789, 200.);
        let next = update(p, &[], CFG).unwrap();
        assert_eq!(next.r.to_bits(), p.r.to_bits());
        assert_eq!(next.sigma.to_bits(), p.sigma.to_bits());
        assert!(next.rd > p.rd);
        close(
            next.rd,
            (p.rd.powi(2) + (SCALE * p.sigma).powi(2)).sqrt(),
            1e-12,
        );
    }

    #[test]
    fn inactivity_cap_is_optional() {
        let p = Rating::default();
        assert!(update(p, &[], CFG).unwrap().rd > 350.);
        let cfg = Config {
            inactive_rd_cap: Some(350.),
            ..CFG
        };
        assert_eq!(update(p, &[], cfg).unwrap(), p);
        for cap in [0., 351., f64::NAN, f64::INFINITY] {
            assert_eq!(
                update(
                    p,
                    &[],
                    Config {
                        inactive_rd_cap: Some(cap),
                        ..CFG
                    }
                ),
                Err(Error::InvalidConfig)
            );
        }
    }

    #[test]
    fn equal_draw_shrinks_both_deviations() {
        let t = replay(&[PLAYER; 2], &[(1, vec![(0, 1, 0.5)])], CFG).unwrap();
        let r = &t.history[0].ratings;
        assert_eq!(r[0], r[1]);
        assert_eq!(r[0].r, PLAYER.r);
        assert!(r[0].rd < PLAYER.rd);
    }

    #[test]
    fn equal_decisive_game_has_opposite_shifts() {
        let t = replay(&[PLAYER; 2], &[(1, vec![(0, 1, 1.)])], CFG).unwrap();
        let r = &t.history[0].ratings;
        assert!(r[0].r > PLAYER.r);
        close(r[0].r + r[1].r, 3000., 1e-12);
        assert_eq!(r[0].rd, r[1].rd);
    }

    #[test]
    fn upset_increases_volatility() {
        let upset = update(PLAYER, &[(rating(1900., 50.), 1.)], CFG).unwrap();
        let expected = update(PLAYER, &[(rating(1100., 50.), 1.)], CFG).unwrap();
        assert!(upset.sigma > PLAYER.sigma && PLAYER.sigma > expected.sigma);
    }

    #[test]
    fn solver_residual_for_both_brackets() {
        for delta in [0.1, 4.] {
            let sigma = volatility(1., 0.06, 2., delta, 0.5).unwrap();
            let t = sigma.powi(2);
            let residual = t * (delta.powi(2) - 3. - t) / (2. * (3. + t).powi(2))
                - (t / 0.06_f64.powi(2)).ln() / 0.25;
            close(residual, 0., 5e-6);
        }
    }

    #[test]
    fn symmetric_prediction_uses_both_rds() {
        let a = rating(1700., 30.);
        let b = rating(1400., 30.);
        let p = win_prob(a, b).unwrap();
        close(p + win_prob(b, a).unwrap(), 1., 1e-15);
        assert_eq!(win_prob(a, a).unwrap(), 0.5);
        assert!(win_prob(rating(a.r, 300.), b).unwrap() < p);
        assert!(win_prob(a, rating(b.r, 300.)).unwrap() < p);
    }

    #[test]
    fn interval_in_rating_points() {
        assert_eq!(PLAYER.interval95().unwrap(), [1108., 1892.]);
    }

    #[test]
    fn pre_period_scoring_and_simultaneous_updates() {
        let t = replay(
            &[PLAYER; 3],
            &[(10, vec![(0, 1, 1.), (0, 2, 1.)]), (11, vec![(0, 1, 0.5)])],
            CFG,
        )
        .unwrap();
        let r = &t.history[0].ratings;
        assert_eq!(r[1], r[2]);
        assert_eq!(r[0], update(PLAYER, &[(PLAYER, 1.); 2], CFG).unwrap());
        assert_eq!(t.history[1].ratings[2], update(r[2], &[], CFG).unwrap());
        let p = win_prob(r[0], r[1]).unwrap();
        let c = t.calibration.unwrap();
        assert_eq!(c.matches, 3);
        close(c.brier, (0.5 + (p - 0.5).powi(2)) / 3., 1e-14);
        close(
            c.log_loss,
            (-2. * 0.5_f64.ln() - 0.5 * (p * (1. - p)).ln()) / 3.,
            1e-14,
        );
    }

    #[test]
    fn no_games_no_calibration() {
        let t = replay(&[PLAYER], &[(1, vec![]), (9, vec![])], CFG).unwrap();
        assert_eq!(t.calibration, None);
        assert_eq!(
            t.history[1].ratings[0],
            update(update(PLAYER, &[], CFG).unwrap(), &[], CFG).unwrap()
        );
    }

    #[test]
    fn replay_ignores_fixture_order_and_detects_tampering() {
        let mut periods = [
            (1, vec![(1, 0, 0.), (0, 2, 0.3), (0, 2, 1.), (2, 1, 0.5)]),
            (2, vec![]),
        ];
        let initial = [PLAYER; 3];
        let mut t = replay(&initial, &periods, CFG).unwrap();
        periods[0].1.reverse();
        verify_replay(&initial, &periods, CFG, &t).unwrap();
        t.history[0].ratings[0].rd += 0.01;
        assert_eq!(
            verify_replay(&initial, &periods, CFG, &t),
            Err(Error::ReplayMismatch)
        );
    }

    #[test]
    fn rejects_bad_period_ids() {
        for id in [1, 2] {
            assert_eq!(
                replay(&[PLAYER], &[(2, vec![]), (id, vec![])], CFG),
                Err(Error::InvalidPeriodOrder)
            );
        }
    }

    #[test]
    fn rejects_self_and_unknown_models() {
        for game in [(0, 0, 1.), (1, 2, 0.), (2, 0, 0.)] {
            assert_eq!(
                replay(&[PLAYER; 2], &[(1, vec![game])], CFG),
                Err(Error::InvalidMatch)
            );
        }
    }

    #[test]
    fn rejects_invalid_ratings() {
        for x in [0., -1., f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for bad in [Rating { rd: x, ..PLAYER }, Rating { sigma: x, ..PLAYER }] {
                assert_eq!(update(bad, &[], CFG), Err(Error::InvalidRating));
                assert_eq!(update(PLAYER, &[(bad, 1.)], CFG), Err(Error::InvalidRating));
            }
            if !x.is_finite() {
                assert_eq!(win_prob(PLAYER, rating(x, 50.)), Err(Error::InvalidRating));
            }
        }
    }

    #[test]
    fn rejects_invalid_scores() {
        for x in [-0.01, 1.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                update(PLAYER, &[(PLAYER, x)], CFG),
                Err(Error::InvalidScore)
            );
            assert_eq!(
                replay(&[PLAYER; 2], &[(1, vec![(0, 1, x)])], CFG),
                Err(Error::InvalidScore)
            );
        }
    }

    #[test]
    fn tau_bounds_are_inclusive() {
        for tau in [-1., 0., 0.199, 1.201, f64::NAN, f64::INFINITY] {
            assert_eq!(
                update(PLAYER, &[], Config { tau, ..CFG }),
                Err(Error::InvalidConfig)
            );
        }
        for tau in [0.2, 1.2] {
            update(PLAYER, &[(PLAYER, 1.)], Config { tau, ..CFG }).unwrap();
        }
    }

    #[test]
    fn twenty_period_skill_recovery() {
        // Shuffled latent ranks, independent logistic outcomes from a fixed LCG.
        let ranks = [3, 0, 7, 5, 2, 6, 1, 4];
        let mut state = 17_u64;
        let mut periods = Vec::new();
        for id in 0..20 {
            let mut games = Vec::new();
            for a in 0..8 {
                for b in a + 1..8 {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let u = (state >> 11) as f64 / (1_u64 << 53) as f64;
                    let p = 1. / (1. + (0.9 * f64::from(ranks[b] - ranks[a])).exp());
                    games.push((a, b, f64::from(u < p)));
                }
            }
            periods.push((id, games));
        }
        let t = replay(&[Rating::default(); 8], &periods, CFG).unwrap();
        let ratings = &t.history[19].ratings;
        let mut order = [0, 1, 2, 3, 4, 5, 6, 7];
        order.sort_by(|&a, &b| ratings[a].r.total_cmp(&ratings[b].r));
        let d2: i32 = order
            .iter()
            .enumerate()
            .map(|(i, &a)| (i as i32 - ranks[a]).pow(2))
            .sum();
        let rho = 1. - 6. * f64::from(d2) / (8. * 63.);
        assert!(rho >= 0.95, "Spearman rho = {rho}");
        let c = t.calibration.unwrap();
        assert_eq!(c.matches, 560);
        assert!(c.brier < 0.25, "Brier = {}", c.brier);
    }
}
