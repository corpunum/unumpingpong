// SPDX-License-Identifier: Apache-2.0
//! Prequential rating evaluation and active Bradley–Terry match selection.
//!
//! Agent IDs are zero-based. All probabilities forecast the first agent's
//! expected score, counting draws as half a win. Score each forecast before
//! updating either player. Losses and information use natural logarithms.
//!
//! The evaluator compares predictors against the same observed schedule.
//! The scheduler has its own joint Gaussian state so that it can also plan
//! from external ratings or monitor residuals from an independent predictor.
//!
//! ```
//! use upp_core::meta_rating_scheduler::*;
//!
//! let mut ratings = MultiEngineTournamentEvaluator::new(6, 32., 0, HedgeConfig::default())?;
//! let mut schedule = ActiveScheduler::new(GaussianPosterior::new(6, 1., 1.)?);
//! let detector = DriftDetector::Cusum(CusumDetector::new(0.25, 5.)?);
//! schedule.enable_drift_detection(detector, 1e-12, 2.)?;
//! if let Some((i, j)) = schedule.select_optimal_pair(Objective::MinTrace, Constraints::default())? {
//!     let score = 1.; // The first player won.
//!     let prediction = ratings.record_match((i, j, score), &[])?;
//!     schedule.record_with_forecast(i, j, ForecastOutcome::new(prediction, score)?)?;
//! }
//! # Ok::<(), Error>(())
//! ```

use crate::{bradley_terry_elo, glicko2_rating as glicko, trueskill_matcher as ts};
use std::{
    collections::{HashMap, HashSet},
    fmt,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidSize,
    InvalidConfig,
    InvalidMatch,
    InvalidForecast,
    InvalidCovariance,
    Unpaired,
    NumericalLimit,
    Glicko(glicko::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSize => "empty sample, invalid pool size or mismatched dimensions",
            Self::InvalidConfig => "invalid scoring, rating or scheduling parameter",
            Self::InvalidMatch => "expected distinct known agents and a valid match result",
            Self::InvalidForecast => "probabilities and scores must be finite and in [0, 1]",
            Self::InvalidCovariance => "expected a finite symmetric positive definite covariance",
            Self::Unpaired => "expected at least two aligned forecasts with identical outcomes",
            Self::NumericalLimit => "calculation exceeded floating-point precision or range",
            Self::Glicko(e) => return write!(f, "Glicko-2 calculation failed: {e}"),
        })
    }
}
impl std::error::Error for Error {}

fn unit(x: f64) -> bool {
    (0.0..=1.0).contains(&x)
}

fn positive(x: f64) -> bool {
    x.is_finite() && x > 0.
}

fn check_pair(n: usize, i: usize, j: usize) -> Result<(), Error> {
    if i == j || i >= n || j >= n {
        return Err(Error::InvalidMatch);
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

// Compensate both the within-class and between-class sums. The Murphy
// identity is checked against an independently accumulated squared loss.
fn sum(xs: impl Iterator<Item = f64>) -> f64 {
    let (mut total, mut correction) = (0., 0.);
    for x in xs {
        let term = x - correction;
        let next = total + term;
        correction = (next - total) - term;
        total = next;
    }
    total
}

// Keep zero variance exact for constant samples, even if n*x/n rounds
// away from x. Callers validate that each sample is nonempty.
fn average(xs: impl ExactSizeIterator<Item = f64> + Clone) -> f64 {
    let mut check = xs.clone();
    let first = check.next().expect("nonempty sample");
    if check.all(|x| x == first) {
        first
    } else {
        let n = xs.len();
        sum(xs) / n as f64
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForecastOutcome {
    pub predicted_prob: f64,
    pub outcome: f64,
}

impl ForecastOutcome {
    pub fn new(predicted_prob: f64, outcome: f64) -> Result<Self, Error> {
        if !unit(predicted_prob) || !unit(outcome) {
            return Err(Error::InvalidForecast);
        }
        Ok(Self {
            predicted_prob,
            outcome,
        })
    }

    fn squared_loss(self) -> f64 {
        (self.predicted_prob - self.outcome).powi(2)
    }

    fn cross_entropy(self, eps: f64) -> f64 {
        let (p, y) = (self.predicted_prob, self.outcome);
        if p == y && (p == 0. || p == 1.) {
            return 0.;
        }
        let (win, loss) = log_probabilities(p, if p == y { 0. } else { eps });
        -y * win - (1. - y) * loss
    }
}

// Clip both tails symmetrically even when 1 - eps would round to 1.
fn log_probabilities(p: f64, eps: f64) -> (f64, f64) {
    if p < eps {
        (eps.ln(), (-eps).ln_1p())
    } else if 1. - p < eps {
        ((-eps).ln_1p(), eps.ln())
    } else {
        (p.ln(), (-p).ln_1p())
    }
}

fn check_eps(eps: f64) -> Result<(), Error> {
    if !(eps > 0. && eps < 0.5) {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

fn check_sample(sample: &[ForecastOutcome]) -> Result<(), Error> {
    if sample.is_empty() {
        return Err(Error::InvalidSize);
    }
    if sample
        .iter()
        .any(|f| !unit(f.predicted_prob) || !unit(f.outcome))
    {
        return Err(Error::InvalidForecast);
    }
    Ok(())
}

/// Mean squared error on the original forecasts, including fractional targets.
pub fn brier_score(sample: &[ForecastOutcome]) -> Result<f64, Error> {
    check_sample(sample)?;
    Ok(sum(sample.iter().map(|f| f.squared_loss())) / sample.len() as f64)
}

/// Mean binary cross entropy in nats. Clip to [eps, 1 − eps] with
/// 0 < eps < 1/2. An exact prediction incurs the target's entropy, zero
/// for certain binary outcomes and ln(2) for a correctly forecast half point.
pub fn log_loss(sample: &[ForecastOutcome], eps: f64) -> Result<f64, Error> {
    check_sample(sample)?;
    check_eps(eps)?;
    Ok(sum(sample.iter().map(|f| f.cross_entropy(eps))) / sample.len() as f64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binning {
    /// One class per distinct forecast.
    Discrete,
    /// Left-closed intervals, with 1 included in the last interval.
    EqualWidth(usize),
    /// Sorted chunks differing by at most one observation. Ties retain
    /// replay order and may span chunks. Empty bins are omitted.
    EqualMass(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalibrationErrors {
    pub ece: f64,
    pub mce: f64,
}

struct ForecastClass {
    count: f64,
    gap: f64,
    resolution: f64,
    squared_loss: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MurphyDecomposition {
    /// Mean squared error after replacing each forecast by its class mean.
    pub brier: f64,
    /// Original Brier score minus the class-mean score. May have either sign.
    pub discretization_gap: f64,
    pub reliability: f64,
    pub resolution: f64,
    pub uncertainty: f64,
    /// One minus the class-mean Brier score divided by the climatology
    /// score. Undefined for a constant outcome.
    pub brier_skill_score: Option<f64>,
    pub calibration: CalibrationErrors,
}

/// Murphy (1973) decomposition on the induced discrete forecast classes.
///
/// For class means p_k and y_k the class loss is (p_k − y_k)² plus
/// Var(Y | k). Total variance gives E[Var(Y | k)] = Var(Y) − Var(y_k).
/// Using empirical population variance keeps this exact for fractional Y,
/// where mean(Y) * (1 − mean(Y)) would overstate uncertainty.
pub fn murphy_decomposition(
    sample: &[ForecastOutcome],
    binning: Binning,
) -> Result<MurphyDecomposition, Error> {
    let raw = brier_score(sample)?;
    if matches!(binning, Binning::EqualMass(0) | Binning::EqualWidth(0)) {
        return Err(Error::InvalidConfig);
    }
    let mut sorted = sample.to_vec();
    sorted.sort_by(|a, b| a.predicted_prob.total_cmp(&b.predicted_prob));
    let n = sample.len();
    let mean = average(sample.iter().map(|f| f.outcome));
    let uncertainty = sum(sample.iter().map(|f| (f.outcome - mean).powi(2))) / n as f64;
    let mut classes = Vec::new();
    let mut start = 0;
    while start < n {
        let rest = &sorted[start..];
        let first = rest[0].predicted_prob;
        let size = match binning {
            Binning::Discrete => rest.partition_point(|f| f.predicted_prob == first),
            Binning::EqualWidth(k) => {
                let bin = |p: f64| ((p * k as f64) as usize).min(k - 1);
                rest.partition_point(|f| bin(f.predicted_prob) == bin(first))
            }
            Binning::EqualMass(k) => n / k + usize::from(classes.len() < n % k),
        };
        let group = &rest[..size];
        let count = size as f64;
        let p = average(group.iter().map(|f| f.predicted_prob));
        let y = average(group.iter().map(|f| f.outcome));
        classes.push(ForecastClass {
            count,
            gap: (p - y).abs(),
            resolution: (y - mean).powi(2),
            squared_loss: sum(group.iter().map(|f| (p - f.outcome).powi(2))),
        });
        start += size;
    }
    let brier = if binning == Binning::Discrete {
        raw
    } else {
        sum(classes.iter().map(|c| c.squared_loss)) / n as f64
    };
    Ok(MurphyDecomposition {
        brier,
        discretization_gap: raw - brier,
        reliability: sum(classes.iter().map(|c| c.count * c.gap.powi(2))) / n as f64,
        resolution: sum(classes.iter().map(|c| c.count * c.resolution)) / n as f64,
        uncertainty,
        brier_skill_score: (uncertainty > 0.).then(|| 1. - brier / uncertainty),
        calibration: CalibrationErrors {
            ece: sum(classes.iter().map(|c| c.count * c.gap)) / n as f64,
            mce: classes.iter().map(|c| c.gap).fold(0., f64::max),
        },
    })
}

/// Frequency-weighted mean and maximum absolute calibration gaps.
pub fn calibration_errors(
    sample: &[ForecastOutcome],
    binning: Binning,
) -> Result<CalibrationErrors, Error> {
    Ok(murphy_decomposition(sample, binning)?.calibration)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PairedLoss {
    /// First forecast's loss minus the second's, averaged over matches.
    pub mean_difference: f64,
    pub standard_error: f64,
    /// Undefined when the paired differences have zero variance.
    pub z_score: Option<f64>,
    /// Fraction won by the first forecast, counting ties as half a win.
    pub win_rate: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PairedComparison {
    pub brier: PairedLoss,
    pub log_loss: PairedLoss,
}

fn paired_loss(differences: &[f64], lag: usize) -> PairedLoss {
    let n = differences.len() as f64;
    let mean = average(differences.iter().copied());
    let wins = differences
        .iter()
        .map(|&x| if x == 0. { 0.5 } else { f64::from(x < 0.) });
    let cross = |k| {
        sum(differences
            .iter()
            .zip(&differences[k..])
            .map(|(x, y)| (x - mean) * (y - mean)))
    };
    let hac = cross(0) + 2. * sum((1..=lag).map(|k| (1. - k as f64 / (lag + 1) as f64) * cross(k)));
    let se = (hac.max(0.) / (n * (n - 1.))).sqrt();
    PairedLoss {
        mean_difference: mean,
        standard_error: se,
        z_score: (se > 0.).then(|| mean / se),
        win_rate: wins.sum::<f64>() / n,
    }
}

/// Diebold–Mariano-style paired loss diagnostics for aligned replays.
/// Bartlett HAC uses lags through L < n with weights 1 − k/(L+1) and a
/// common n−1 divisor, so L=0 gives the paired sample SE exactly.
pub fn paired_comparison(
    first: &[ForecastOutcome],
    second: &[ForecastOutcome],
    eps: f64,
    lag: usize,
) -> Result<PairedComparison, Error> {
    check_eps(eps)?;
    if first.len() < 2 || first.len() != second.len() {
        return Err(Error::Unpaired);
    }
    if lag >= first.len() {
        return Err(Error::InvalidConfig);
    }
    check_sample(first)?;
    check_sample(second)?;
    let mut brier = Vec::with_capacity(first.len());
    let mut log = Vec::with_capacity(first.len());
    for (&a, &b) in first.iter().zip(second) {
        if a.outcome != b.outcome {
            return Err(Error::Unpaired);
        }
        brier.push(a.squared_loss() - b.squared_loss());
        log.push(a.cross_entropy(eps) - b.cross_entropy(eps));
    }
    Ok(PairedComparison {
        brier: paired_loss(&brier, lag),
        log_loss: paired_loss(&log, lag),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    Brier,
    LogLoss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pooling {
    Linear,
    /// Pool clipped log odds with the normalized expert weights.
    LogOdds,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HedgeConfig {
    pub loss: Loss,
    pub pooling: Pooling,
    /// Positive learning rate.
    pub eta: f64,
    /// Discount exponent on prior weights, in (0, 1].
    pub gamma: f64,
    /// Fraction of mass redistributed uniformly after each update.
    pub alpha_share: f64,
    /// Symmetric clipping for log loss and log odds.
    pub eps: f64,
}

impl Default for HedgeConfig {
    fn default() -> Self {
        Self {
            loss: Loss::LogLoss,
            pooling: Pooling::Linear,
            eta: 1.,
            gamma: 1.,
            alpha_share: 0.,
            eps: 1e-15,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForecastStream {
    pub forecasts: Vec<ForecastOutcome>,
    /// Undiscounted total under the configured Hedge loss.
    pub cumulative_loss: f64,
}

/// Online Hedge with optional discounting and Fixed Share. Before sharing,
/// w'_m is proportional to w_m^gamma exp(−eta loss_m). The default linear
/// pool with unit log-loss learning rate implements Bayesian model averaging
/// for binary outcomes (subject to clipping).
#[derive(Clone, Debug, PartialEq)]
pub struct MetaRatingAggregator {
    config: HedgeConfig,
    // Preserve finite log weights even when their exponentials underflow.
    log_weights: Vec<f64>,
    weights: Vec<f64>,
    past_weights: Vec<f64>,
    streams: Vec<ForecastStream>,
    meta: ForecastStream,
}

impl MetaRatingAggregator {
    pub fn new(experts: usize, config: HedgeConfig) -> Result<Self, Error> {
        if experts == 0 || experts > isize::MAX as usize / size_of::<ForecastStream>() {
            return Err(Error::InvalidSize);
        }
        check_eps(config.eps)?;
        if !positive(config.eta)
            || !(config.gamma > 0. && config.gamma <= 1.)
            || !unit(config.alpha_share)
        {
            return Err(Error::InvalidConfig);
        }
        let prior = 1. / experts as f64;
        Ok(Self {
            config,
            log_weights: vec![prior.ln(); experts],
            weights: vec![prior; experts],
            past_weights: Vec::new(),
            streams: vec![ForecastStream::default(); experts],
            meta: ForecastStream::default(),
        })
    }

    /// Simplex weights for the next forecast.
    pub fn weights(&self) -> &[f64] {
        &self.weights
    }

    /// Weights used for each recorded forecast in chronological order.
    pub fn weight_history(&self) -> impl ExactSizeIterator<Item = &[f64]> {
        self.past_weights.chunks_exact(self.weights.len())
    }

    /// Constituent streams in predictor slot order.
    pub fn experts(&self) -> &[ForecastStream] {
        &self.streams
    }

    pub fn meta(&self) -> &ForecastStream {
        &self.meta
    }

    /// Undiscounted loss relative to the single best expert in hindsight.
    /// A negative value means the mixture beat every constituent.
    pub fn regret(&self) -> f64 {
        self.meta.cumulative_loss
            - self
                .streams
                .iter()
                .map(|s| s.cumulative_loss)
                .fold(f64::INFINITY, f64::min)
    }

    pub fn predict(&self, probabilities: &[f64]) -> Result<f64, Error> {
        if probabilities.len() != self.weights.len() {
            return Err(Error::InvalidSize);
        }
        if !probabilities.iter().all(|&p| unit(p)) {
            return Err(Error::InvalidForecast);
        }
        let value = sum(self.weights.iter().zip(probabilities).map(|(&w, &p)| {
            w * match self.config.pooling {
                Pooling::Linear => p,
                Pooling::LogOdds => {
                    let (a, b) = log_probabilities(p, self.config.eps);
                    a - b
                }
            }
        }));
        Ok(match self.config.pooling {
            Pooling::Linear => value.clamp(0., 1.),
            Pooling::LogOdds => sigmoid(value),
        })
    }

    /// Return the pre-update pooled forecast and learn from one score.
    /// Invalid input leaves all weights and histories untouched.
    pub fn observe(&mut self, probabilities: &[f64], outcome: f64) -> Result<f64, Error> {
        let pooled = self.predict(probabilities)?;
        let meta = ForecastOutcome::new(pooled, outcome)?;
        let config = self.config;
        let loss = |f: ForecastOutcome| match config.loss {
            Loss::Brier => f.squared_loss(),
            Loss::LogLoss => f.cross_entropy(config.eps),
        };
        let forecasts = probabilities.iter().map(|&predicted_prob| ForecastOutcome {
            predicted_prob,
            outcome,
        });
        let mut logits: Vec<_> = forecasts
            .clone()
            .zip(&self.log_weights)
            .map(|(f, &prior)| config.gamma * prior - config.eta * loss(f))
            .collect();
        if !logits.iter().all(|x| x.is_finite()) {
            return Err(Error::NumericalLimit);
        }
        let max = logits.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let normalizer = sum(logits.iter().map(|z| (z - max).exp())).ln();
        let floor = config.alpha_share / logits.len() as f64;
        self.past_weights.extend_from_slice(&self.weights);
        for (z, w) in logits.iter_mut().zip(&mut self.weights) {
            *z = (*z - max) - normalizer;
            *w = (1. - config.alpha_share) * z.exp() + floor;
            if floor > 0. {
                *z = w.ln();
            }
        }
        self.log_weights = logits;
        for (stream, f) in self.streams.iter_mut().zip(forecasts) {
            stream.cumulative_loss += loss(f);
            stream.forecasts.push(f);
        }
        self.meta.cumulative_loss += loss(meta);
        self.meta.forecasts.push(meta);
        Ok(pooled)
    }
}

/// Parallel live state for one agent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ratings {
    pub elo: f64,
    pub glicko: glicko::Rating,
    pub trueskill: ts::SkillRating,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Elo,
    Glicko2,
    TrueSkill,
    Custom(usize),
    Meta,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Evaluation {
    pub engine: Engine,
    pub matches: usize,
    pub brier: f64,
    pub log_loss: f64,
    pub ece: f64,
    pub mce: f64,
    pub cumulative_loss: f64,
}

/// One Glicko-2 period per appearance, default TrueSkill environment and
/// configurable Elo K. Idle agents retain their ratings. External predictors
/// supply one pre-match probability per custom slot in a fixed order.
#[derive(Clone, Debug, PartialEq)]
pub struct MultiEngineTournamentEvaluator {
    ratings: Vec<Ratings>,
    elo_k: f64,
    aggregator: MetaRatingAggregator,
}

impl MultiEngineTournamentEvaluator {
    pub fn new(
        n: usize,
        elo_k: f64,
        custom_slots: usize,
        config: HedgeConfig,
    ) -> Result<Self, Error> {
        if n < 2 || n > isize::MAX as usize / size_of::<Ratings>() {
            return Err(Error::InvalidSize);
        }
        if !positive(elo_k) {
            return Err(Error::InvalidConfig);
        }
        let initial = Ratings {
            elo: 1500.,
            glicko: glicko::Rating::default(),
            trueskill: ts::TrueSkillEnv::default().initial_rating(),
        };
        Ok(Self {
            ratings: vec![initial; n],
            elo_k,
            aggregator: MetaRatingAggregator::new(
                custom_slots.checked_add(3).ok_or(Error::InvalidSize)?,
                config,
            )?,
        })
    }

    pub fn ratings(&self) -> &[Ratings] {
        &self.ratings
    }

    pub fn aggregator(&self) -> &MetaRatingAggregator {
        &self.aggregator
    }

    fn probabilities(&self, i: usize, j: usize, custom: &[f64]) -> Result<Vec<f64>, Error> {
        check_pair(self.ratings.len(), i, j)?;
        if custom.len() != self.aggregator.weights.len() - 3 {
            return Err(Error::InvalidSize);
        }
        let (a, b) = (self.ratings[i], self.ratings[j]);
        let elo = sigmoid((a.elo - b.elo) / bradley_terry_elo::SCALE);
        let g = glicko::win_prob(a.glicko, b.glicko).map_err(Error::Glicko)?;
        let (win, draw, _) = ts::predict_outcome_probabilities(
            &[a.trueskill],
            &[b.trueskill],
            &ts::TrueSkillEnv::default(),
        );
        let mut probabilities = vec![elo, g, win + 0.5 * draw];
        probabilities.extend_from_slice(custom);
        Ok(probabilities)
    }

    /// Expected score for the first agent, without advancing any engine.
    pub fn predict(&self, i: usize, j: usize, custom: &[f64]) -> Result<f64, Error> {
        self.aggregator.predict(&self.probabilities(i, j, custom)?)
    }

    /// Return the prequential meta forecast. TrueSkill needs a categorical
    /// result, so the accepted match scores are 0, 1/2 and 1.
    pub fn record_match(&mut self, (i, j, y): glicko::Match, custom: &[f64]) -> Result<f64, Error> {
        let result = match y {
            1. => ts::Outcome::WinA,
            0.5 => ts::Outcome::Draw,
            0. => ts::Outcome::WinB,
            _ => return Err(Error::InvalidMatch),
        };
        let probabilities = self.probabilities(i, j, custom)?;
        let (mut a, mut b) = (self.ratings[i], self.ratings[j]);
        let change = self.elo_k * (y - probabilities[0]);
        a.elo += change;
        b.elo -= change;
        let update = |player, opponent, score| {
            glicko::update(player, &[(opponent, score)], glicko::Config::default())
                .map_err(Error::Glicko)
        };
        (a.glicko, b.glicko) = (
            update(a.glicko, b.glicko, y)?,
            update(b.glicko, a.glicko, 1. - y)?,
        );
        (a.trueskill, b.trueskill) = ts::update_1v1(
            a.trueskill,
            b.trueskill,
            result,
            &ts::TrueSkillEnv::default(),
        );
        if [a, b].iter().any(|r| {
            !r.elo.is_finite() || !r.trueskill.mu.is_finite() || !positive(r.trueskill.sigma)
        }) {
            return Err(Error::NumericalLimit);
        }
        let pooled = self.aggregator.observe(&probabilities, y)?;
        self.ratings[i] = a;
        self.ratings[j] = b;
        Ok(pooled)
    }

    /// Replay the built-in engines chronologically. For custom predictors,
    /// call record_match with their live forecasts at each step.
    pub fn replay(&mut self, matches: &[glicko::Match]) -> Result<(), Error> {
        for &game in matches {
            self.record_match(game, &[])?;
        }
        Ok(())
    }

    /// Prequential score table in expert order followed by the meta forecast.
    /// Brier and log loss use raw forecasts. Only calibration uses bins.
    pub fn evaluation(&self, bins: Binning) -> Result<Vec<Evaluation>, Error> {
        let agg = &self.aggregator;
        agg.streams
            .iter()
            .chain([&agg.meta])
            .enumerate()
            .map(|(index, stream)| {
                let engine = match index {
                    0 => Engine::Elo,
                    1 => Engine::Glicko2,
                    2 => Engine::TrueSkill,
                    i if i == agg.streams.len() => Engine::Meta,
                    i => Engine::Custom(i - 3),
                };
                let sample = &stream.forecasts;
                let calibration = calibration_errors(sample, bins)?;
                Ok(Evaluation {
                    engine,
                    matches: sample.len(),
                    brier: brier_score(sample)?,
                    log_loss: log_loss(sample, agg.config.eps)?,
                    ece: calibration.ece,
                    mce: calibration.mce,
                    cumulative_loss: stream.cumulative_loss,
                })
            })
            .collect()
    }
}

pub type Pair = (usize, usize);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PairMetrics {
    pub probability: f64,
    pub fisher_weight: f64,
    /// Prior variance of the skill difference.
    pub contrast_variance: f64,
    pub delta_trace: f64,
    /// Entropy reduction in nats under the local Gaussian approximation.
    pub info_gain: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Objective {
    MinTrace,
    MaxInfoGain,
    /// t * delta_trace + (1 − t) * info_gain, for a trace weight t in [0, 1].
    Hybrid(f64),
}

impl Objective {
    fn score(self, metrics: PairMetrics) -> f64 {
        match self {
            Self::MinTrace => metrics.delta_trace,
            Self::MaxInfoGain => metrics.info_gain,
            Self::Hybrid(t) => t * metrics.delta_trace + (1. - t) * metrics.info_gain,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Constraints<'a> {
    /// Exclude unordered pairs seen in the last k recorded matches.
    pub cooldown: usize,
    /// Either orientation bans the pair for this selection.
    pub banned: &'a [Pair],
}

/// Full Gaussian approximation in log-strength units. The link is
/// sigmoid((mu_i − mu_j)/beta). Set beta to 1 for standard Bradley–Terry.
/// Construction validates the prior once, keeping candidate scoring O(n).
#[derive(Clone, Debug, PartialEq)]
pub struct GaussianPosterior {
    mu: Vec<f64>,
    sigma: Vec<Vec<f64>>,
    beta: f64,
}

fn check_dimensions(n: usize, beta: f64) -> Result<(), Error> {
    if n < 2 || n.saturating_mul(n) > isize::MAX as usize / size_of::<f64>() {
        return Err(Error::InvalidSize);
    }
    if !positive(beta) || !positive(beta.powi(2)) || !positive(beta.recip().powi(2)) {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

impl GaussianPosterior {
    /// Independent, zero-mean prior with standard deviation sigma0.
    pub fn new(n: usize, sigma0: f64, beta: f64) -> Result<Self, Error> {
        check_dimensions(n, beta)?;
        if !positive(sigma0) || !positive(sigma0.powi(2)) {
            return Err(Error::InvalidCovariance);
        }
        let mut sigma = vec![vec![0.; n]; n];
        for (i, row) in sigma.iter_mut().enumerate() {
            row[i] = sigma0.powi(2);
        }
        Ok(Self {
            mu: vec![0.; n],
            sigma,
            beta,
        })
    }

    /// Accept a dense prior in agent order. Positive Cholesky pivots are
    /// required because log determinant and inverse need full rank.
    pub fn from_state(mu: Vec<f64>, sigma: Vec<Vec<f64>>, beta: f64) -> Result<Self, Error> {
        let n = mu.len();
        check_dimensions(n, beta)?;
        if sigma.len() != n || sigma.iter().any(|row| row.len() != n) {
            return Err(Error::InvalidSize);
        }
        if !mu.iter().all(|x| x.is_finite()) {
            return Err(Error::InvalidConfig);
        }
        let mut lower = vec![vec![0.; n]; n];
        for i in 0..n {
            for j in 0..=i {
                if !sigma[i][j].is_finite() || sigma[i][j] != sigma[j][i] {
                    return Err(Error::InvalidCovariance);
                }
                let pivot = sigma[i][j] - sum((0..j).map(|k| lower[i][k] * lower[j][k]));
                lower[i][j] = if i == j {
                    if !positive(pivot) {
                        return Err(Error::InvalidCovariance);
                    }
                    pivot.sqrt()
                } else {
                    pivot / lower[j][j]
                };
            }
        }
        Ok(Self { mu, sigma, beta })
    }

    pub fn mu(&self) -> &[f64] {
        &self.mu
    }

    pub fn sigma(&self) -> &[Vec<f64>] {
        &self.sigma
    }

    pub fn trace(&self) -> f64 {
        sum(self.sigma.iter().enumerate().map(|(i, row)| row[i]))
    }

    /// Let a = e_i − e_j, v = Σa and s = a'v. Sherman–Morrison reduces
    /// the trace by w ||v||² / (1 + ws). The determinant lemma gives the
    /// entropy drop ln(1 + ws)/2. No candidate covariance is allocated.
    pub fn pair_metrics(&self, i: usize, j: usize) -> Result<PairMetrics, Error> {
        check_pair(self.mu.len(), i, j)?;
        let z = (self.mu[i] - self.mu[j]) / self.beta;
        let probability = sigmoid(z);
        // The opposite tail avoids cancellation when p rounds to one.
        let w = probability * sigmoid(-z) / self.beta.powi(2);
        let v = |k: usize| self.sigma[k][i] - self.sigma[k][j];
        let s = v(i) - v(j);
        let norm_sq = sum((0..self.mu.len()).map(|k| v(k).powi(2)));
        let delta_trace = (w / (1. + w * s)) * norm_sq;
        // Losing the identity term would turn the precision update into
        // an exact projection and could make the posterior singular.
        if !z.is_finite() || !positive(s) || 1. + w * s == w * s || !delta_trace.is_finite() {
            return Err(Error::NumericalLimit);
        }
        Ok(PairMetrics {
            probability,
            fisher_weight: w,
            contrast_variance: s,
            delta_trace,
            info_gain: (w * s).ln_1p() / 2.,
        })
    }

    // One local Newton step with score (y − p) a / beta. For lookahead
    // use zero innovation, preserving the mean and updating only Σ.
    fn updated(
        &self,
        (i, j): Pair,
        metrics: PairMetrics,
        outcome: Option<f64>,
    ) -> Result<Self, Error> {
        let mut next = self.clone();
        let denominator = 1. + metrics.fisher_weight * metrics.contrast_variance;
        let factor = metrics.fisher_weight / denominator;
        let innovation =
            outcome.map_or(0., |y| (y - metrics.probability) / self.beta / denominator);
        let v: Vec<_> = self.sigma.iter().map(|row| row[i] - row[j]).collect();
        for (r, &vr) in v.iter().enumerate() {
            next.mu[r] += innovation * vr;
            if !next.mu[r].is_finite() {
                return Err(Error::NumericalLimit);
            }
            for (c, &vc) in v[..=r].iter().enumerate() {
                let x = (-factor * vr).mul_add(vc, self.sigma[r][c]);
                if !x.is_finite() || (r == c && x <= 0.) {
                    return Err(Error::NumericalLimit);
                }
                // Mirror a single triangle to enforce exact symmetry.
                next.sigma[r][c] = x;
                next.sigma[c][r] = x;
            }
        }
        Ok(next)
    }

    /// Add independent process noise to one skill. The increment is the
    /// PSD matrix inflation_var * e_i e_i', preserving positive definiteness.
    pub fn inject_drift_uncertainty(&mut self, i: usize, inflation_var: f64) -> Result<(), Error> {
        if i >= self.mu.len() {
            return Err(Error::InvalidMatch);
        }
        if !positive(inflation_var) {
            return Err(Error::InvalidConfig);
        }
        let inflated = self.sigma[i][i] + inflation_var;
        if !inflated.is_finite() || inflated == self.sigma[i][i] {
            return Err(Error::NumericalLimit);
        }
        self.sigma[i][i] = inflated;
        Ok(())
    }
}

fn canonical(i: usize, j: usize) -> Pair {
    (i.min(j), i.max(j))
}

/// Active matchmaker. Selection is read-only. Only actual observations
/// advance the cooldown clock, detector histories and joint posterior.
#[derive(Clone, Debug)]
pub struct ActiveScheduler {
    posterior: GaussianPosterior,
    last_played: HashMap<Pair, usize>,
    matches: usize,
    monitoring: Option<Monitoring>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MatchUpdate {
    /// Predicted gain before any drift inflation.
    pub metrics: PairMetrics,
    /// Triggering agent and its alarm, in match order.
    pub alarms: Vec<(usize, DriftAlarm)>,
}

impl ActiveScheduler {
    pub fn new(posterior: GaussianPosterior) -> Self {
        Self {
            posterior,
            last_played: HashMap::new(),
            matches: 0,
            monitoring: None,
        }
    }

    pub fn posterior(&self) -> &GaussianPosterior {
        &self.posterior
    }

    pub fn inject_drift_uncertainty(&mut self, i: usize, inflation_var: f64) -> Result<(), Error> {
        self.posterior.inject_drift_uncertainty(i, inflation_var)
    }

    /// Start a separate copy of the detector for each agent.
    pub fn enable_drift_detection(
        &mut self,
        detector: DriftDetector,
        eps: f64,
        inflation_var: f64,
    ) -> Result<(), Error> {
        if !positive(eps) || !positive(inflation_var) {
            return Err(Error::InvalidConfig);
        }
        self.monitoring = Some(Monitoring {
            detectors: vec![detector; self.posterior.mu.len()],
            eps,
            inflation_var,
        });
        Ok(())
    }

    /// Apply a match with the scheduler's own pre-match expected score as
    /// the residual baseline. Fractional observations are supported.
    pub fn record_match(&mut self, i: usize, j: usize, y: f64) -> Result<MatchUpdate, Error> {
        self.record(i, j, y, None)
    }

    /// Use an external prequential forecast for drift detection, e.g. the
    /// value returned by MultiEngineTournamentEvaluator::record_match.
    /// The posterior always uses its own Bradley–Terry score and curvature.
    pub fn record_with_forecast(
        &mut self,
        i: usize,
        j: usize,
        forecast: ForecastOutcome,
    ) -> Result<MatchUpdate, Error> {
        self.record(i, j, forecast.outcome, Some(forecast.predicted_prob))
    }

    fn record(
        &mut self,
        i: usize,
        j: usize,
        y: f64,
        forecast: Option<f64>,
    ) -> Result<MatchUpdate, Error> {
        if !unit(y) || forecast.is_some_and(|p| !unit(p)) {
            return Err(Error::InvalidForecast);
        }
        let metrics = self.posterior.pair_metrics(i, j)?;
        let mut next = self.posterior.updated((i, j), metrics, Some(y))?;
        let mut alarms = Vec::new();
        if let Some(monitor) = &mut self.monitoring {
            let z = standardized_residual(forecast.unwrap_or(metrics.probability), y, monitor.eps)?;
            let mut detectors = [monitor.detectors[i], monitor.detectors[j]];
            for (detector, (agent, residual)) in detectors.iter_mut().zip([(i, z), (j, -z)]) {
                if let Some(alarm) = detector.update(residual)? {
                    next.inject_drift_uncertainty(agent, monitor.inflation_var)?;
                    alarms.push((agent, alarm));
                }
            }
            [monitor.detectors[i], monitor.detectors[j]] = detectors;
        }
        self.posterior = next;
        self.matches += 1;
        self.last_played.insert(canonical(i, j), self.matches);
        Ok(MatchUpdate { metrics, alarms })
    }

    /// Globally best eligible pair with lexicographic tie breaks, or None
    /// when every pair is excluded.
    pub fn select_optimal_pair(
        &self,
        objective: Objective,
        constraints: Constraints<'_>,
    ) -> Result<Option<Pair>, Error> {
        Ok(self.select_optimal_round(1, objective, constraints)?.pop())
    }

    /// Greedily plan up to k vertex-disjoint matches. Recompute the gains
    /// after each hypothetical observation, including its effect on agents
    /// correlated with either endpoint. This is a lookahead heuristic for
    /// the batch objective. Each constituent choice is an exact maximizer.
    pub fn select_optimal_round(
        &self,
        k: usize,
        objective: Objective,
        constraints: Constraints<'_>,
    ) -> Result<Vec<Pair>, Error> {
        if matches!(objective, Objective::Hybrid(t) if !unit(t)) {
            return Err(Error::InvalidConfig);
        }
        let n = self.posterior.mu.len();
        let mut excluded = HashSet::new();
        for &(i, j) in constraints.banned {
            check_pair(n, i, j)?;
            excluded.insert(canonical(i, j));
        }
        if constraints.cooldown > 0 {
            let cutoff = self.matches.saturating_sub(constraints.cooldown);
            excluded.extend(
                self.last_played
                    .iter()
                    .filter_map(|(&pair, &last)| (last > cutoff).then_some(pair)),
            );
        }
        let mut used = vec![false; n];
        let mut round = Vec::new();
        let mut lookahead = None;
        let limit = k.min(n / 2);
        while round.len() < limit {
            let posterior = lookahead.as_ref().unwrap_or(&self.posterior);
            let mut best = None;
            let mut best_score = f64::NEG_INFINITY;
            for i in 0..n {
                if used[i] {
                    continue;
                }
                for (j, &busy) in used.iter().enumerate().skip(i + 1) {
                    if busy || excluded.contains(&(i, j)) {
                        continue;
                    }
                    let metrics = posterior.pair_metrics(i, j)?;
                    let score = objective.score(metrics);
                    if score > best_score {
                        best_score = score;
                        best = Some(((i, j), metrics));
                    }
                }
            }
            let Some((pair, metrics)) = best else { break };
            used[pair.0] = true;
            used[pair.1] = true;
            round.push(pair);
            if round.len() < limit {
                lookahead = Some(posterior.updated(pair, metrics, None)?);
            }
        }
        Ok(round)
    }
}

/// Signed surprise from the perspective of the forecast's first agent.
/// The opponent gets exactly the negative residual, including for draws.
pub fn standardized_residual(p: f64, y: f64, eps: f64) -> Result<f64, Error> {
    ForecastOutcome::new(p, y)?;
    if !positive(eps) {
        return Err(Error::InvalidConfig);
    }
    Ok((y - p) / (p * (1. - p)).max(eps).sqrt())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DriftAlarm {
    pub direction: Direction,
    pub statistic: f64,
    /// One-based observation number for this agent.
    pub step: usize,
    /// First observation after the triggering side last had zero evidence.
    pub estimated_change_point: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct Excursion {
    statistic: f64,
    start: usize,
}

impl Excursion {
    fn advance(&mut self, value: f64, tolerance: f64, step: usize) -> Result<(), Error> {
        if self.statistic == 0. {
            self.start = step;
        }
        let next = self.statistic + value - tolerance;
        if !next.is_finite() {
            return Err(Error::NumericalLimit);
        }
        self.statistic = next.max(0.);
        Ok(())
    }
}

/// Dual-sided CUSUM on standardized residuals. The positive and negative
/// recursions accumulate max(0, g + sign * z − k). An alarm clears both
/// excursions while preserving the absolute observation clock.
#[derive(Clone, Copy, Debug)]
pub struct CusumDetector {
    k: f64,
    h: f64,
    step: usize,
    pos: Excursion,
    neg: Excursion,
}

impl CusumDetector {
    pub fn new(k: f64, h: f64) -> Result<Self, Error> {
        if !k.is_finite() || k < 0. || !positive(h) {
            return Err(Error::InvalidConfig);
        }
        Ok(Self {
            k,
            h,
            step: 0,
            pos: Excursion::default(),
            neg: Excursion::default(),
        })
    }

    pub fn update(&mut self, z: f64) -> Result<Option<DriftAlarm>, Error> {
        if !z.is_finite() {
            return Err(Error::InvalidForecast);
        }
        let mut next = *self;
        next.step += 1;
        next.pos.advance(z, self.k, next.step)?;
        next.neg.advance(-z, self.k, next.step)?;
        let mut alarm = None;
        for (direction, side) in [(Direction::Up, next.pos), (Direction::Down, next.neg)] {
            if side.statistic >= self.h {
                alarm = Some(DriftAlarm {
                    direction,
                    statistic: side.statistic,
                    step: next.step,
                    estimated_change_point: side.start,
                });
                next.pos = Excursion::default();
                next.neg = Excursion::default();
                break;
            }
        }
        *self = next;
        Ok(alarm)
    }
}

/// Two-sided Page–Hinkley. Center z_t at the running mean including z_t.
/// A reflected cumulative sum is the cumulative deviation minus its
/// running minimum. Reset both sums and the estimated mean on alarm.
#[derive(Clone, Copy, Debug)]
pub struct PageHinkleyDetector {
    deviations: CusumDetector,
    count: usize,
    mean: f64,
}

impl PageHinkleyDetector {
    pub fn new(delta: f64, lambda: f64) -> Result<Self, Error> {
        Ok(Self {
            deviations: CusumDetector::new(delta, lambda)?,
            count: 0,
            mean: 0.,
        })
    }

    pub fn update(&mut self, z: f64) -> Result<Option<DriftAlarm>, Error> {
        let count = self.count + 1;
        let mean = self.mean + (z - self.mean) / count as f64;
        let alarm = self.deviations.update(z - mean)?;
        (self.count, self.mean) = if alarm.is_some() {
            (0, 0.)
        } else {
            (count, mean)
        };
        Ok(alarm)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DriftDetector {
    Cusum(CusumDetector),
    PageHinkley(PageHinkleyDetector),
}

impl DriftDetector {
    pub fn update(&mut self, z: f64) -> Result<Option<DriftAlarm>, Error> {
        match self {
            Self::Cusum(d) => d.update(z),
            Self::PageHinkley(d) => d.update(z),
        }
    }
}

#[derive(Clone, Debug)]
struct Monitoring {
    detectors: Vec<DriftDetector>,
    eps: f64,
    inflation_var: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use Binning::*;
    use Objective::*;

    const EPS: f64 = 1e-15;

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() < tolerance,
            "{actual:?} vs {expected:?}, tolerance {tolerance:e}"
        );
    }

    fn f(p: f64, y: f64) -> ForecastOutcome {
        ForecastOutcome::new(p, y).unwrap()
    }

    fn decompose(sample: &[ForecastOutcome], bins: Binning) -> MurphyDecomposition {
        let d = murphy_decomposition(sample, bins).unwrap();
        close(d.brier, d.reliability - d.resolution + d.uncertainty, 1e-12);
        close(
            d.brier + d.discretization_gap,
            brier_score(sample).unwrap(),
            1e-12,
        );
        d
    }

    #[test]
    fn brier_counts_fractional_draws_as_half_points() {
        let sample = [f(0.75, 1.), f(0.5, 0.), f(0.25, 0.5), f(0.5, 0.5)];
        assert_eq!(brier_score(&sample), Ok(0.09375));
    }

    #[test]
    fn log_loss_exact_hits_and_symmetric_clipping() {
        for eps in [0.01, EPS, 1e-100] {
            assert_eq!(log_loss(&[f(1., 1.), f(0., 0.)], eps), Ok(0.));
            for miss in [f(0., 1.), f(1., 0.)] {
                close(log_loss(&[miss], eps).unwrap(), -eps.ln(), 1e-14);
            }
            close(log_loss(&[f(0.5, 0.5)], eps).unwrap(), 2_f64.ln(), 1e-15);
        }
    }

    #[test]
    fn log_loss_decreases_toward_binary_target() {
        let mut previous = f64::INFINITY;
        for i in 0..=100 {
            let p = i as f64 / 100.;
            let loss = log_loss(&[f(p, 1.)], EPS).unwrap();
            assert!(loss < previous);
            close(loss, log_loss(&[f(1. - p, 0.)], EPS).unwrap(), 1e-13);
            previous = loss;
        }
    }

    #[test]
    fn murphy_discrete_forecast_reference_values() {
        let sample = [f(0.25, 0.), f(0.25, 1.), f(0.75, 1.), f(0.75, 1.)];
        let d = decompose(&sample, Discrete);
        assert_eq!(d.discretization_gap, 0.);
        assert_eq!(d.reliability, 0.0625);
        assert_eq!(d.resolution, 0.0625);
        assert_eq!(d.uncertainty, 0.1875);
        assert_eq!(d.brier, 0.1875);
    }

    #[test]
    fn murphy_perfect_forecaster_with_draws() {
        let sample = [f(0., 0.), f(0.5, 0.5), f(1., 1.)];
        let d = decompose(&sample, Discrete);
        assert_eq!(d.brier, 0.);
        assert_eq!(d.reliability, 0.);
        assert_eq!(d.resolution, d.uncertainty);
        assert_eq!(d.uncertainty, 1. / 6.);
        assert_eq!(d.brier_skill_score, Some(1.));
    }

    #[test]
    fn murphy_climatology_has_zero_skill() {
        let d = decompose(&[f(0.25, 0.), f(0.25, 0.5)], Discrete);
        assert_eq!(d.reliability, 0.);
        assert_eq!(d.resolution, 0.);
        assert_eq!(d.brier_skill_score, Some(0.));
    }

    #[test]
    fn constant_target_has_no_skill_denominator() {
        for y in [0., 0.1, 0.5, 1.] {
            let d = decompose(&[f(0.3, y); 3], Discrete);
            assert_eq!(d.uncertainty, 0.);
            assert_eq!(d.brier_skill_score, None);
        }
    }

    #[test]
    fn overconfidence_carries_a_reliability_penalty() {
        let d = decompose(&[f(0.99, 0.), f(0.01, 1.)], EqualWidth(2));
        close(d.reliability, 0.9801, 1e-14);
        assert!(d.brier_skill_score.unwrap() < -2.9);
    }

    #[test]
    fn binning_gap_can_have_either_sign() {
        let good = decompose(&[f(0.1, 0.), f(0.9, 1.)], EqualWidth(1));
        let bad = decompose(&[f(0.1, 1.), f(0.9, 0.)], EqualMass(1));
        close(good.brier, 0.25, 1e-15);
        close(good.discretization_gap, -0.24, 1e-15);
        close(bad.discretization_gap, 0.56, 1e-15);
    }

    #[test]
    fn murphy_identity_across_large_continuous_and_discrete_samples() {
        let sample: Vec<_> = (0..20_003)
            .map(|i| f((i * 13 % 1009) as f64 / 1008., (i * 7 % 11) as f64 / 10.))
            .collect();
        for bins in [
            Discrete,
            EqualWidth(1),
            EqualWidth(17),
            EqualMass(63),
            EqualMass(40_000),
        ] {
            let d = decompose(&sample, bins);
            assert!(d.calibration.ece <= d.calibration.mce);
            if bins == Discrete {
                close(d.discretization_gap, 0., 1e-15);
            }
        }
    }

    #[test]
    fn ece_and_mce_differ_for_width_and_mass() {
        let sample = [f(0.9, 1.), f(0.1, 0.), f(0.3, 1.), f(0.2, 0.)];
        let width = calibration_errors(&sample, EqualWidth(2)).unwrap();
        let mass = calibration_errors(&sample, EqualMass(2)).unwrap();
        close(width.ece, 0.125, 1e-15);
        close(width.mce, 1. / 3. - 0.2, 1e-15);
        close(mass.ece, 0.275, 1e-15);
        close(mass.mce, 0.4, 1e-15);
    }

    #[test]
    fn width_bins_include_right_endpoint_and_skip_empty_bins() {
        let d = decompose(&[f(0., 0.), f(0.75, 1.), f(1., 0.)], EqualWidth(4));
        assert_eq!(d.calibration.mce, 0.375);
        assert_eq!(d.calibration.ece, 0.25);
    }

    #[test]
    fn invalid_scores_bins_and_clipping_are_rejected() {
        for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1, 1.1] {
            assert_eq!(ForecastOutcome::new(x, 0.), Err(Error::InvalidForecast));
            assert_eq!(ForecastOutcome::new(0.5, x), Err(Error::InvalidForecast));
            let bad = [ForecastOutcome {
                predicted_prob: x,
                outcome: 1.,
            }];
            assert!(brier_score(&bad).is_err());
            assert!(log_loss(&bad, EPS).is_err());
            assert!(calibration_errors(&bad, Discrete).is_err());
        }
        let sample = [f(0.5, 0.)];
        for eps in [0., -EPS, 0.5, 1., f64::NAN] {
            assert_eq!(log_loss(&sample, eps), Err(Error::InvalidConfig));
        }
        for bins in [EqualWidth(0), EqualMass(0)] {
            assert!(murphy_decomposition(&sample, bins).is_err());
        }
        assert_eq!(brier_score(&[]), Err(Error::InvalidSize));
    }

    #[test]
    fn paired_diagnostic_matches_hand_computed_sample_se() {
        // Differences [-1/4, -1/4, 0], n=3, sample variance=1/48.
        let a = [f(1., 1.), f(0., 0.), f(0.5, 0.5)];
        let b = [f(0.5, 1.), f(0.5, 0.), f(0.5, 0.5)];
        let d = paired_comparison(&a, &b, EPS, 0).unwrap();
        close(d.brier.mean_difference, -1. / 6., 1e-15);
        close(d.brier.standard_error, 1. / 12., 1e-15);
        close(d.brier.z_score.unwrap(), -2., 1e-14);
        close(d.brier.win_rate, 5. / 6., 1e-15);
        close(d.log_loss.mean_difference, -2. * 2_f64.ln() / 3., 1e-15);
        close(d.log_loss.z_score.unwrap(), -2., 1e-14);
        assert_eq!(d.log_loss.win_rate, d.brier.win_rate);
    }

    #[test]
    fn bartlett_hac_accounts_for_serial_dependence() {
        let a = [f(1., 1.), f(1., 1.), f(0., 1.), f(0., 1.)];
        let b = [f(0.5, 1.); 4];
        // Centered differences are [-.5, -.5, .5, .5]. Lag-1 product sum = .25.
        let d = paired_comparison(&a, &b, EPS, 1).unwrap();
        close(d.brier.standard_error, (1.25_f64 / 12.).sqrt(), 1e-15);
        let swapped = paired_comparison(&b, &a, EPS, 1).unwrap();
        assert_eq!(d.brier.standard_error, swapped.brier.standard_error);
        close(
            d.log_loss.z_score.unwrap(),
            -swapped.log_loss.z_score.unwrap(),
            1e-14,
        );
    }

    #[test]
    fn paired_degenerate_and_unaligned_replays() {
        let rows = [f(0.3, 1.); 3];
        let d = paired_comparison(&rows, &rows, EPS, 0).unwrap();
        assert_eq!(d.brier.z_score, None);
        assert_eq!(d.log_loss.standard_error, 0.);
        assert_eq!(d.brier.win_rate, 0.5);
        assert_eq!(
            paired_comparison(&rows, &rows[..2], EPS, 0),
            Err(Error::Unpaired)
        );
        assert_eq!(
            paired_comparison(&rows, &[f(0.3, 0.); 3], EPS, 0),
            Err(Error::Unpaired)
        );
        assert!(paired_comparison(&rows, &rows, EPS, 3).is_err());
    }

    fn simplex(agg: &MetaRatingAggregator) {
        close(agg.weights().iter().sum(), 1., 1e-14);
        assert!(agg.weights().iter().all(|&w| unit(w)));
    }

    #[test]
    fn default_hedge_is_bayesian_updating_for_binary_results() {
        let mut a = MetaRatingAggregator::new(2, HedgeConfig::default()).unwrap();
        assert_eq!(a.observe(&[0.8, 0.2], 1.).unwrap(), 0.5);
        close(a.weights()[0], 0.8, 1e-15);
        close(a.observe(&[0.6, 0.7], 0.).unwrap(), 0.62, 1e-15);
        close(a.weights()[0], 0.32 / 0.38, 1e-15);
        close(a.meta().cumulative_loss, -0.19_f64.ln(), 1e-14);
        close(a.regret(), (0.32_f64 / 0.19).ln(), 1e-14);
    }

    #[test]
    fn discounted_brier_update_and_uniform_share_are_applied_in_order() {
        let config = HedgeConfig {
            gamma: 0.5,
            eta: 2.,
            alpha_share: 0.2,
            loss: Loss::Brier,
            ..Default::default()
        };
        let mut a = MetaRatingAggregator::new(2, config).unwrap();
        a.observe(&[0., 1.], 0.).unwrap();
        let posterior = 0.1 + 0.8 / (1. + (-2_f64).exp());
        close(a.weights()[0], posterior, 1e-15);
        a.observe(&[0., 1.], 0.5).unwrap();
        let discounted = posterior.sqrt() / (posterior.sqrt() + (1. - posterior).sqrt());
        close(a.weights()[0], 0.1 + 0.8 * discounted, 1e-15);
        assert_eq!(a.experts()[0].cumulative_loss, 0.25);
        assert_eq!(a.experts()[1].cumulative_loss, 1.25);
    }

    #[test]
    fn fixed_share_tracks_a_switch_without_losing_simplex_mass() {
        for loss in [Loss::LogLoss, Loss::Brier] {
            let config = HedgeConfig {
                loss,
                eta: 3.,
                alpha_share: 0.03,
                gamma: 0.985,
                ..Default::default()
            };
            let mut a = MetaRatingAggregator::new(3, config).unwrap();
            for t in 0..400 {
                a.observe(&[0.99, 0.01, 0.5], f64::from(t < 200)).unwrap();
                simplex(&a);
                assert!(a.weights().iter().all(|&w| w >= 0.01));
                if t == 199 {
                    assert!(a.weights()[0] > 0.94);
                }
                if t == 215 {
                    assert!(a.weights()[1] > 0.94);
                }
            }
            assert!(a.regret() < 0.);
        }
    }

    #[test]
    fn log_weights_recover_after_probability_underflow() {
        let mut a = MetaRatingAggregator::new(2, HedgeConfig::default()).unwrap();
        for _ in 0..300 {
            a.observe(&[0.99, 0.01], 1.).unwrap();
        }
        assert_eq!(a.weights()[1], 0.);
        for _ in 0..301 {
            a.observe(&[0.99, 0.01], 0.).unwrap();
        }
        simplex(&a);
        close(a.weights()[1], 0.99, 1e-10);
    }

    #[test]
    fn weight_history_reconstructs_one_step_ahead_forecasts() {
        let mut a = MetaRatingAggregator::new(3, HedgeConfig::default()).unwrap();
        for t in 0..50 {
            let p = (t + 1) as f64 / 51.;
            a.observe(&[p, 0.5, 1. - p], f64::from(t > 20)).unwrap();
        }
        assert_eq!(a.weight_history().len(), a.meta().forecasts.len());
        for (t, weights) in a.weight_history().enumerate() {
            close(weights.iter().sum(), 1., 1e-14);
            let predicted = weights
                .iter()
                .zip(a.experts())
                .map(|(w, stream)| w * stream.forecasts[t].predicted_prob)
                .sum();
            close(a.meta().forecasts[t].predicted_prob, predicted, 1e-14);
        }
    }

    #[test]
    fn linear_and_log_odds_pools_stay_between_experts() {
        let linear = MetaRatingAggregator::new(2, HedgeConfig::default()).unwrap();
        let odds = MetaRatingAggregator::new(
            2,
            HedgeConfig {
                pooling: Pooling::LogOdds,
                ..Default::default()
            },
        )
        .unwrap();
        close(linear.predict(&[0.5, 0.8]).unwrap(), 0.65, 1e-15);
        close(odds.predict(&[0.5, 0.8]).unwrap(), 2. / 3., 1e-15);
        for a in [&linear, &odds] {
            close(a.predict(&[0., 1.]).unwrap(), 0.5, 1e-14);
            for k in 1..99 {
                let p = k as f64 / 100.;
                let q = a.predict(&[p, 0.99]).unwrap();
                assert!((p..=0.99).contains(&q));
            }
        }
    }

    #[test]
    fn invalid_hedge_config_and_failed_observations_are_atomic() {
        let base = HedgeConfig::default();
        for config in [
            HedgeConfig { gamma: 0., ..base },
            HedgeConfig { gamma: 1.1, ..base },
            HedgeConfig {
                eta: f64::INFINITY,
                ..base
            },
            HedgeConfig { eta: -1., ..base },
            HedgeConfig {
                alpha_share: f64::NAN,
                ..base
            },
            HedgeConfig {
                alpha_share: 1.1,
                ..base
            },
            HedgeConfig { eps: 0., ..base },
        ] {
            assert_eq!(
                MetaRatingAggregator::new(2, config),
                Err(Error::InvalidConfig)
            );
        }
        assert!(MetaRatingAggregator::new(0, base).is_err());
        let mut agg = MetaRatingAggregator::new(2, base).unwrap();
        let before = agg.clone();
        assert!(agg.observe(&[0.8], 0.).is_err());
        assert!(agg.observe(&[0.8, 0.9], f64::NAN).is_err());
        assert!(agg.observe(&[0.2, f64::INFINITY], 1.).is_err());
        assert_eq!(agg, before);
    }

    #[test]
    fn native_rating_bridges_use_the_same_pre_match_state() {
        let mut e = MultiEngineTournamentEvaluator::new(3, 40., 0, HedgeConfig::default()).unwrap();
        let prior = e.ratings()[0];
        let first = e.record_match((0, 1, 1.), &[]).unwrap();
        close(first, 0.5, 1e-15);
        let (a, b) = (e.ratings()[0], e.ratings()[1]);
        assert_eq!((a.elo, b.elo), (1520., 1480.));
        assert_eq!(e.ratings()[2], prior);
        for (rating, y) in [(a, 1.), (b, 0.)] {
            assert_eq!(
                rating.glicko,
                glicko::update(
                    prior.glicko,
                    &[(prior.glicko, y)],
                    glicko::Config::default()
                )
                .unwrap()
            );
        }
        let env = ts::TrueSkillEnv::default();
        assert_eq!(
            (a.trueskill, b.trueskill),
            ts::update_1v1(prior.trueskill, prior.trueskill, ts::Outcome::WinA, &env)
        );
        let p = e.predict(0, 1, &[]).unwrap();
        close(p + e.predict(1, 0, &[]).unwrap(), 1., 1e-14);
        assert!(p > 0.5);
        assert_eq!(e.record_match((0, 1, 0.5), &[]).unwrap(), p);
        let streams = e.aggregator().experts();
        close(
            streams[0].forecasts[1].predicted_prob,
            1. / (1. + 10_f64.powf(-0.1)),
            1e-15,
        );
        assert_eq!(
            streams[1].forecasts[1],
            f(glicko::win_prob(a.glicko, b.glicko).unwrap(), 0.5)
        );
        let (win, draw, _) =
            ts::predict_outcome_probabilities(&[a.trueskill], &[b.trueskill], &env);
        assert_eq!(streams[2].forecasts[1], f(win + 0.5 * draw, 0.5));
    }

    #[test]
    fn replay_table_compares_all_four_prequential_streams() {
        let mut e = MultiEngineTournamentEvaluator::new(5, 24., 0, HedgeConfig::default()).unwrap();
        let matches: Vec<_> = (0..125)
            .map(|t| {
                let i = t % 5;
                let j = (i + 1 + (t / 5) % 4) % 5;
                (i, j, if t % 7 == 0 { 0.5 } else { f64::from(i > j) })
            })
            .collect();
        e.replay(&matches).unwrap();
        let report = e.evaluation(EqualMass(7)).unwrap();
        assert_eq!(
            report.iter().map(|r| r.engine).collect::<Vec<_>>(),
            [
                Engine::Elo,
                Engine::Glicko2,
                Engine::TrueSkill,
                Engine::Meta
            ]
        );
        let agg = e.aggregator();
        simplex(agg);
        for (row, stream) in report.iter().zip(agg.experts().iter().chain([agg.meta()])) {
            assert_eq!(row.matches, matches.len());
            assert!(row.brier < 0.25 && row.log_loss < 2_f64.ln());
            assert!(unit(row.ece) && row.ece <= row.mce);
            close(
                row.cumulative_loss,
                row.log_loss * row.matches as f64,
                1e-12,
            );
            assert_eq!(stream.forecasts.len(), row.matches);
            close(stream.forecasts[0].predicted_prob, 0.5, 1e-14);
            for (prediction, game) in stream.forecasts.iter().zip(&matches) {
                assert_eq!(prediction.outcome, game.2);
            }
            assert_eq!(brier_score(&stream.forecasts).unwrap(), row.brier);
        }
        let best = report[..3]
            .iter()
            .map(|x| x.cumulative_loss)
            .fold(f64::INFINITY, f64::min);
        close(agg.regret(), report[3].cumulative_loss - best, 1e-12);
    }

    #[test]
    fn replay_adapts_to_an_accurate_custom_predictor() {
        let mut e = MultiEngineTournamentEvaluator::new(4, 32., 2, HedgeConfig::default()).unwrap();
        for t in 0..60 {
            // Alternating side advantage known to the fourth predictor.
            let p = if t % 2 == 0 { 0.99 } else { 0.01 };
            let i = t / 2 % 4;
            e.record_match((i, (i + 1) % 4, f64::from(p > 0.5)), &[p, 1. - p])
                .unwrap();
            simplex(e.aggregator());
        }
        assert!(e.aggregator().weights()[3] > 0.999);
        let rows = e.evaluation(EqualWidth(10)).unwrap();
        assert_eq!(rows[3].engine, Engine::Custom(0));
        assert_eq!(rows[4].engine, Engine::Custom(1));
        assert_eq!(rows[5].engine, Engine::Meta);
        assert!(rows[5].brier < rows[0].brier);
    }

    #[test]
    fn failed_replay_step_preserves_ratings_and_history() {
        let config = HedgeConfig::default();
        assert!(MultiEngineTournamentEvaluator::new(1, 16., 0, config).is_err());
        assert!(MultiEngineTournamentEvaluator::new(2, f64::NAN, 0, config).is_err());
        let mut e = MultiEngineTournamentEvaluator::new(2, 16., 1, config).unwrap();
        e.record_match((0, 1, 0.5), &[0.4]).unwrap();
        let before = e.clone();
        for game in [(0, 0, 1.), (2, 1, 0.), (0, 1, 0.25), (0, 1, f64::NAN)] {
            assert!(e.record_match(game, &[0.5]).is_err());
        }
        assert!(e.record_match((0, 1, 1.), &[]).is_err());
        assert!(e.record_match((0, 1, 1.), &[1.1]).is_err());
        assert_eq!(e, before);
    }

    fn scheduler(n: usize) -> ActiveScheduler {
        ActiveScheduler::new(GaussianPosterior::new(n, 1., 1.).unwrap())
    }

    // Independent dense Gauss–Jordan reference. SPD inputs have positive
    // pivots without row swaps. Their product is the determinant.
    fn inverse_log_det(input: &[Vec<f64>]) -> (Vec<Vec<f64>>, f64) {
        let n = input.len();
        let mut a = input.to_vec();
        let mut inv = vec![vec![0.; n]; n];
        let mut log_det = 0.;
        for (i, row) in inv.iter_mut().enumerate() {
            row[i] = 1.;
        }
        for i in 0..n {
            let pivot = a[i][i];
            assert!(pivot > 0.);
            log_det += pivot.ln();
            for x in a[i].iter_mut().chain(&mut inv[i]) {
                *x /= pivot;
            }
            for j in 0..n {
                if j != i {
                    let scale = a[j][i];
                    for k in 0..n {
                        a[j][k] -= scale * a[i][k];
                        inv[j][k] -= scale * inv[i][k];
                    }
                }
            }
        }
        (inv, log_det)
    }

    #[test]
    fn sherman_morrison_matches_dense_precision_inverse() {
        let mut s = ActiveScheduler::new(GaussianPosterior::new(7, 1.7, 0.8).unwrap());
        for t in 0..50 {
            let i = t % 7;
            let j = (i + 1 + t / 7 % 6) % 7;
            let prior = s.posterior();
            let (mut precision, _) = inverse_log_det(prior.sigma());
            let p = 1. / (1. + ((prior.mu()[j] - prior.mu()[i]) / 0.8).exp());
            let w = p * (1. - p) / 0.8_f64.powi(2);
            precision[i][i] += w;
            precision[j][j] += w;
            precision[i][j] -= w;
            precision[j][i] -= w;
            let (expected, _) = inverse_log_det(&precision);
            s.record_match(i, j, (t % 3) as f64 / 2.).unwrap();
            let actual = s.posterior().sigma();
            for (r, row) in expected.iter().enumerate() {
                for (c, &x) in row.iter().enumerate() {
                    close(actual[r][c], x, 1e-10);
                    assert_eq!(actual[r][c], actual[c][r]);
                }
            }
        }
    }

    #[test]
    fn delta_trace_equals_observed_strict_reduction_on_every_match() {
        let mut s = scheduler(8);
        for t in 0..250 {
            let (i, j) = s
                .select_optimal_pair(MinTrace, Constraints::default())
                .unwrap()
                .unwrap();
            let trace = s.posterior().trace();
            let expected = s.posterior().pair_metrics(i, j).unwrap();
            let update = s.record_match(i, j, f64::from(t % 3 != 0)).unwrap();
            assert_eq!(update.metrics, expected);
            let actual = trace - s.posterior().trace();
            assert!(actual > 0.);
            close(expected.delta_trace, actual, 1e-12);
        }
    }

    #[test]
    fn information_gain_equals_half_log_determinant_drop() {
        let mut s = scheduler(6);
        for t in 0..60 {
            let (i, j) = s
                .select_optimal_pair(MaxInfoGain, Constraints::default())
                .unwrap()
                .unwrap();
            let before = inverse_log_det(s.posterior().sigma()).1;
            let metrics = s.posterior().pair_metrics(i, j).unwrap();
            s.record_match(i, j, (t % 3) as f64 / 2.).unwrap();
            let after = inverse_log_det(s.posterior().sigma()).1;
            assert!(before > after);
            close(metrics.info_gain, 0.5 * (before - after), 1e-10);
        }
    }

    #[test]
    fn performance_scale_affects_fisher_and_newton_step() {
        let mut s = ActiveScheduler::new(GaussianPosterior::new(3, 2., 2.).unwrap());
        let metrics = s.record_match(1, 0, 1.).unwrap().metrics;
        assert_eq!(metrics.probability, 0.5);
        assert_eq!(metrics.contrast_variance, 8.);
        assert_eq!(metrics.fisher_weight, 1. / 16.);
        close(s.posterior().mu()[0], -2. / 3., 1e-15);
        close(s.posterior().mu()[1], 2. / 3., 1e-15);
        assert_eq!(s.posterior().mu()[2], 0.);
        close(s.posterior().sigma()[1][0], 2. / 3., 1e-15);
    }

    #[test]
    fn covariance_is_outcome_independent_and_opposite_results_reverse_means() {
        let mut win = scheduler(3);
        let mut lose = win.clone();
        let mut draw = win.clone();
        win.record_match(0, 2, 1.).unwrap();
        lose.record_match(0, 2, 0.).unwrap();
        draw.record_match(0, 2, 0.5).unwrap();
        assert_eq!(win.posterior().sigma(), lose.posterior().sigma());
        assert_eq!(win.posterior().sigma(), draw.posterior().sigma());
        assert_eq!(draw.posterior().mu(), &[0.; 3]);
        assert_eq!(win.posterior().mu()[0], -lose.posterior().mu()[0]);
    }

    #[test]
    fn objectives_can_prefer_different_pairs() {
        let s = ActiveScheduler::new(
            GaussianPosterior::from_state(
                vec![2.5, 0., 0.],
                vec![vec![9., 0., 0.], vec![0., 4., 0.], vec![0., 0., 4.]],
                1.,
            )
            .unwrap(),
        );
        let pick = |obj| {
            s.select_optimal_pair(obj, Constraints::default())
                .unwrap()
                .unwrap()
        };
        assert_eq!(pick(MinTrace), (0, 1));
        assert_eq!(pick(MaxInfoGain), (1, 2));
        assert_eq!(pick(Hybrid(0.)), pick(MaxInfoGain));
        assert_eq!(pick(Hybrid(1.)), pick(MinTrace));
        assert_eq!(pick(Hybrid(0.5)), pick(MinTrace));
    }

    #[test]
    fn greedy_round_is_disjoint_capped_and_read_only() {
        let s = scheduler(9);
        let before = s.posterior().clone();
        let constraints = Constraints {
            banned: &[(1, 0)],
            cooldown: 0,
        };
        let full = s
            .select_optimal_round(usize::MAX, MinTrace, constraints)
            .unwrap();
        assert_eq!(full.len(), 4);
        assert_eq!(full[0], (0, 2));
        let agents: HashSet<_> = full.iter().flat_map(|&(i, j)| [i, j]).collect();
        assert_eq!(agents.len(), 8);
        for k in 0..=4 {
            assert_eq!(
                s.select_optimal_round(k, MinTrace, constraints).unwrap(),
                full[..k]
            );
        }
        assert_eq!(s.posterior(), &before);
    }

    #[test]
    fn round_lookahead_changes_the_next_disjoint_pair() {
        // Observing 0−1 explains most of agent 2's variance. Without the
        // hypothetical update, the next pair would still include 2.
        let s = ActiveScheduler::new(
            GaussianPosterior::from_state(
                vec![0.; 5],
                vec![
                    vec![13., 0., 4., 0., 0.],
                    vec![0., 13., -4., 0., 0.],
                    vec![4., -4., 4., 0., 0.],
                    vec![0., 0., 0., 3., 0.],
                    vec![0., 0., 0., 0., 2.8],
                ],
                1.,
            )
            .unwrap(),
        );
        let gain = |i, j| s.posterior().pair_metrics(i, j).unwrap().info_gain;
        assert!(gain(2, 3) > gain(3, 4));
        let round = s
            .select_optimal_round(2, MaxInfoGain, Constraints::default())
            .unwrap();
        assert_eq!(round, [(0, 1), (3, 4)]);
    }

    #[test]
    fn cooldown_counts_actual_matches_and_bans_are_unordered() {
        let mut s = scheduler(3);
        let constraints = Constraints {
            cooldown: 2,
            banned: &[(2, 0), (1, 2)],
        };
        let pick = |s: &ActiveScheduler| s.select_optimal_pair(MinTrace, constraints).unwrap();
        assert_eq!(pick(&s), Some((0, 1)));
        s.record_match(1, 0, 1.).unwrap();
        assert_eq!(pick(&s), None);
        s.record_match(2, 0, 0.).unwrap();
        assert_eq!(pick(&s), None);
        s.record_match(2, 1, 0.5).unwrap();
        assert_eq!(pick(&s), Some((0, 1)));
    }

    #[test]
    fn malformed_nonfinite_singular_and_indefinite_priors_are_rejected() {
        let prior = |sigma| GaussianPosterior::from_state(vec![0.; 2], sigma, 1.);
        assert_eq!(prior(vec![vec![1.], vec![0., 1.]]), Err(Error::InvalidSize));
        for matrix in [
            vec![vec![1., 2.], vec![2., 1.]],
            vec![vec![1., 1.], vec![1., 1.]],
            vec![vec![1., 0.], vec![0.01, 1.]],
            vec![vec![f64::NAN, 0.], vec![0., 1.]],
            vec![vec![1., 0.], vec![0., f64::INFINITY]],
        ] {
            assert_eq!(prior(matrix), Err(Error::InvalidCovariance));
        }
        assert!(GaussianPosterior::new(usize::MAX, 1., 1.).is_err());
        assert!(GaussianPosterior::new(2, 0., 1.).is_err());
        assert!(GaussianPosterior::new(2, 1., f64::INFINITY).is_err());
        assert!(GaussianPosterior::from_state(
            vec![0., f64::NAN],
            vec![vec![1., 0.], vec![0., 1.]],
            1.
        )
        .is_err());
    }

    #[test]
    fn invalid_match_constraints_and_inflation_preserve_state() {
        let mut s = scheduler(3);
        let before = s.posterior().clone();
        for (i, j) in [(0, 0), (0, 3), (usize::MAX, 2)] {
            assert_eq!(s.record_match(i, j, 1.), Err(Error::InvalidMatch));
            let constraints = Constraints {
                banned: &[(i, j)],
                cooldown: 0,
            };
            assert_eq!(
                s.select_optimal_pair(MinTrace, constraints),
                Err(Error::InvalidMatch)
            );
        }
        assert!(s.record_match(0, 1, f64::NAN).is_err());
        assert!(s.record_match(0, 1, -0.5).is_err());
        assert!(s.inject_drift_uncertainty(0, -0.1).is_err());
        assert!(s.inject_drift_uncertainty(3, 10.).is_err());
        for t in [f64::NAN, -0.1, 1.01] {
            assert!(s
                .select_optimal_pair(Hybrid(t), Constraints::default())
                .is_err());
        }
        assert_eq!(s.posterior(), &before);
    }

    #[test]
    fn unrepresentable_update_leaves_a_positive_definite_prior_intact() {
        let prior = GaussianPosterior::new(2, 1e10, 1.).unwrap();
        let mut s = ActiveScheduler::new(prior.clone());
        assert_eq!(s.record_match(0, 1, 0.5), Err(Error::NumericalLimit));
        assert_eq!(s.posterior(), &prior);
    }

    // Reproducible, independent fixture and performance draws. Use the
    // same uniform performance draw for both policies on each step.
    fn uniform(state: &mut u64) -> f64 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (*state >> 11) as f64 / (1_u64 << 53) as f64
    }

    #[test]
    fn min_trace_beats_seeded_random_in_final_trace_and_skill_rmse() {
        const N: usize = 12;
        const TRIALS: usize = 64;
        let mut traces = [0.; 2];
        let mut errors = [0.; 2];
        for seed in 1..=TRIALS {
            let mut rng = seed as u64;
            let mut skills: Vec<_> = (0..N)
                .map(|_| {
                    (-2. * (1. - uniform(&mut rng)).ln()).sqrt()
                        * (std::f64::consts::TAU * uniform(&mut rng)).cos()
                })
                .collect();
            bradley_terry_elo::center(&mut skills);
            let mut policies = [scheduler(N), scheduler(N)];
            for _ in 0..36 {
                let active = policies[0]
                    .select_optimal_pair(MinTrace, Constraints::default())
                    .unwrap()
                    .unwrap();
                let a = (uniform(&mut rng) * N as f64) as usize;
                let b = (uniform(&mut rng) * (N - 1) as f64) as usize;
                let random = canonical(a, b + usize::from(b >= a));
                let draw = uniform(&mut rng);
                for (policy, (i, j)) in policies.iter_mut().zip([active, random]) {
                    let p = sigmoid(skills[i] - skills[j]);
                    policy.record_match(i, j, f64::from(draw < p)).unwrap();
                }
            }
            for (k, policy) in policies.iter().enumerate() {
                traces[k] += policy.posterior().trace();
                errors[k] += policy
                    .posterior()
                    .mu()
                    .iter()
                    .zip(&skills)
                    .map(|(estimate, truth)| (estimate - truth).powi(2))
                    .sum::<f64>();
            }
        }
        let rmse = errors.map(|sse| (sse / (N * TRIALS) as f64).sqrt());
        assert!(traces[0] < traces[1], "{traces:?}");
        assert!(rmse[0] < rmse[1], "{rmse:?}");
    }

    fn detectors(k: f64, h: f64) -> [DriftDetector; 2] {
        [
            DriftDetector::Cusum(CusumDetector::new(k, h).unwrap()),
            DriftDetector::PageHinkley(PageHinkleyDetector::new(k, h).unwrap()),
        ]
    }

    #[test]
    fn standardized_surprise_is_signed_and_bounded_at_certainty() {
        close(standardized_residual(0.2, 1., EPS).unwrap(), 2., 1e-14);
        close(standardized_residual(0.8, 0., EPS).unwrap(), -2., 1e-14);
        assert_eq!(standardized_residual(0.5, 0.5, EPS), Ok(0.));
        assert_eq!(standardized_residual(1., 0., 0.01), Ok(-10.));
        assert_eq!(standardized_residual(0., 1., 0.01), Ok(10.));
    }

    #[test]
    fn calibrated_stationary_sequence_has_no_false_alarms() {
        for mut d in detectors(0.2, 4.) {
            for _ in 0..500 {
                for (p, y) in [
                    (0.5, 0.),
                    (0.5, 1.),
                    (0.25, 1.),
                    (0.25, 0.),
                    (0.25, 0.),
                    (0.25, 0.),
                    (0.5, 0.5),
                ] {
                    let z = standardized_residual(p, y, EPS).unwrap();
                    assert_eq!(d.update(z).unwrap(), None);
                }
            }
        }
    }

    #[test]
    fn cusum_exact_threshold_and_reset_preserve_absolute_steps() {
        let mut d = CusumDetector::new(0.25, 1.5).unwrap();
        assert_eq!(d.update(1.).unwrap(), None);
        let first = d.update(1.).unwrap().unwrap();
        assert_eq!(
            first,
            DriftAlarm {
                direction: Direction::Up,
                statistic: 1.5,
                step: 2,
                estimated_change_point: 1,
            }
        );
        assert_eq!(d.update(-1.).unwrap(), None);
        let second = d.update(-1.).unwrap().unwrap();
        assert_eq!(
            second,
            DriftAlarm {
                direction: Direction::Down,
                statistic: 1.5,
                step: 4,
                estimated_change_point: 3,
            }
        );
    }

    #[test]
    fn page_hinkley_centers_on_running_mean_and_relearns_after_alarm() {
        let mut d = PageHinkleyDetector::new(0., 1.).unwrap();
        assert_eq!(d.update(2.).unwrap(), None);
        let alarm = d.update(4.).unwrap().unwrap();
        assert_eq!(alarm.statistic, 1.);
        assert_eq!(alarm.estimated_change_point, 2);
        for _ in 0..100 {
            assert_eq!(d.update(4.).unwrap(), None);
        }
        let regression = d.update(2.).unwrap().unwrap();
        assert_eq!(regression.step, 103);
        assert_eq!(regression.direction, Direction::Down);
    }

    fn assert_shift(y: f64, direction: Direction) {
        for mut d in detectors(0.2, 4.) {
            for t in 0..200 {
                let score = if t < 190 { f64::from(t % 2 == 0) } else { 0.5 };
                let z = standardized_residual(0.5, score, EPS).unwrap();
                assert_eq!(d.update(z).unwrap(), None);
            }
            let z = standardized_residual(0.5, y, EPS).unwrap();
            let alarm = (0..7).find_map(|_| d.update(z).unwrap()).unwrap();
            assert_eq!(alarm.direction, direction);
            assert!(alarm.statistic >= 4.);
            assert!((205..=207).contains(&alarm.step));
            assert_eq!(alarm.estimated_change_point, 201);
        }
    }

    #[test]
    fn both_detectors_localize_an_upward_skill_jump() {
        assert_shift(1., Direction::Up);
    }

    #[test]
    fn both_detectors_localize_a_downward_regression() {
        assert_shift(0., Direction::Down);
    }

    #[test]
    fn alarms_on_opposite_sides_use_each_agents_own_clock() {
        let mut s = scheduler(3);
        s.enable_drift_detection(
            DriftDetector::Cusum(CusumDetector::new(0., 1.).unwrap()),
            EPS,
            3.,
        )
        .unwrap();
        s.record_match(1, 0, 0.5).unwrap();
        let update = s.record_match(1, 2, 0.).unwrap();
        assert_eq!(update.alarms.len(), 2);
        let [(a, down), (b, up)] = update.alarms[..] else {
            unreachable!()
        };
        assert_eq!((a, down.direction, down.step), (1, Direction::Down, 2));
        assert_eq!((b, up.direction, up.step), (2, Direction::Up, 1));
    }

    #[test]
    fn closed_loop_alarm_inflates_only_shifted_agent_and_changes_next_pair() {
        for detector in detectors(0.2, 2.2) {
            let mut s = scheduler(6);
            s.enable_drift_detection(detector, EPS, 12.).unwrap();
            // The upgraded agent starts with the most observations. Rotate
            // opponents so that no single opponent also crosses a threshold.
            for t in 0..40 {
                let update = s.record_match(5, t % 5, 0.5).unwrap();
                assert!(update.alarms.is_empty());
            }
            let mut control = ActiveScheduler::new(s.posterior().clone());
            let alarm = (0..5)
                .find_map(|i| {
                    control.record_match(5, i, 1.).unwrap();
                    let update = s.record_with_forecast(5, i, f(0.5, 1.)).unwrap();
                    assert!(update.alarms.len() <= 1);
                    update.alarms.first().copied()
                })
                .unwrap();
            assert_eq!(alarm.0, 5);
            assert_eq!(alarm.1.direction, Direction::Up);
            assert_eq!(alarm.1.estimated_change_point, 41);
            let mut reference = control.posterior().clone();
            reference.inject_drift_uncertainty(5, 12.).unwrap();
            assert_eq!(s.posterior(), &reference);
            close(
                s.posterior().sigma()[5][5] - control.posterior().sigma()[5][5],
                12.,
                1e-14,
            );
            GaussianPosterior::from_state(reference.mu, reference.sigma, 1.).unwrap();
            for objective in [MinTrace, MaxInfoGain] {
                let next = |policy: &ActiveScheduler| {
                    policy
                        .select_optimal_pair(objective, Constraints::default())
                        .unwrap()
                        .unwrap()
                };
                assert_ne!(next(&control).1, 5);
                assert_eq!(next(&s).1, 5);
            }
        }
    }

    #[test]
    fn detector_errors_do_not_advance_the_clock_or_posterior() {
        for x in [-1., f64::NAN, f64::INFINITY] {
            assert!(CusumDetector::new(x, 2.).is_err());
            assert!(PageHinkleyDetector::new(0., x).is_err());
            assert!(standardized_residual(0.5, 0.5, x).is_err());
        }
        let mut d = CusumDetector::new(0., 1.).unwrap();
        assert!(d.update(f64::NAN).is_err());
        assert_eq!(d.update(1.).unwrap().unwrap().step, 1);
        let mut s = scheduler(2);
        let before = s.posterior().clone();
        assert!(s
            .enable_drift_detection(DriftDetector::Cusum(d), 0., 1.)
            .is_err());
        let bad = ForecastOutcome {
            predicted_prob: f64::NAN,
            outcome: 1.,
        };
        assert!(s.record_with_forecast(0, 1, bad).is_err());
        assert_eq!(s.posterior(), &before);
    }
}
