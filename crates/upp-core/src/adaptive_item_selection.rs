// SPDX-License-Identifier: Apache-2.0
//! Offline 2PL/3PL adaptive tests. Record each response once, then call
//! [Cat::next_item] with the current MAP or EAP ability. Exposure counts
//! are supplied by the caller and category caps apply to one test.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidItem,
    InvalidPrior,
    InvalidTheta,
    InvalidTarget,
    DuplicateId,
    UnknownItem,
    AlreadyAnswered,
    NumericalLimit,
    NoConvergence,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidItem => "expected finite a > 0, finite b and 0 <= c < 0.5",
            Self::InvalidPrior => "expected finite prior mean and positive finite prior sigma",
            Self::InvalidTheta => "expected finite ability",
            Self::InvalidTarget => "expected positive finite target SE",
            Self::DuplicateId => "duplicate item ID",
            Self::UnknownItem => "unknown item ID",
            Self::AlreadyAnswered => "item already answered",
            Self::NumericalLimit => "posterior exceeds floating-point range",
            Self::NoConvergence => "MAP iteration did not converge",
        })
    }
}
impl std::error::Error for Error {}

fn finite(x: f64) -> Result<f64, Error> {
    x.is_finite().then_some(x).ok_or(Error::NumericalLimit)
}

#[derive(Clone, Debug)]
pub struct Item {
    pub item_id: String,
    pub category: String,
    pub exposures: usize,
    a: f64,
    b: f64,
    c: f64,
}

// Keep both logistic tails. In particular 1 - sigmoid(41) rounds to zero.
struct Curve {
    s: f64,
    q: f64,
    p: f64,
    z: f64,
}

impl Item {
    /// Set c = 0 for 2PL. The default category is empty and exposure is zero.
    pub fn new(id: impl Into<String>, a: f64, b: f64, c: f64) -> Result<Self, Error> {
        if !a.is_finite() || a <= 0.0 || !b.is_finite() || !(0.0..0.5).contains(&c) {
            return Err(Error::InvalidItem);
        }
        Ok(Self {
            item_id: id.into(),
            category: String::new(),
            exposures: 0,
            a,
            b,
            c,
        })
    }

    fn curve(&self, theta: f64) -> Result<Curve, Error> {
        if !theta.is_finite() {
            return Err(Error::InvalidTheta);
        }
        let z = self.a * (theta - self.b);
        let t = (-z.abs()).exp();
        let large = 1.0 / (1.0 + t);
        let small = t * large;
        let (s, q) = if z >= 0.0 {
            (large, small)
        } else {
            (small, large)
        };
        let p = if z >= 0.0 {
            1.0 - (1.0 - self.c) * q
        } else {
            self.c + (1.0 - self.c) * s
        };
        Ok(Curve { s, q, p, z })
    }

    pub fn probability(&self, theta: f64) -> Result<f64, Error> {
        Ok(self.curve(theta)?.p)
    }

    pub fn derivative(&self, theta: f64) -> Result<f64, Error> {
        let Curve { s, q, .. } = self.curve(theta)?;
        Ok(self.a * (1.0 - self.c) * s * q)
    }

    pub fn information(&self, theta: f64) -> Result<f64, Error> {
        let Curve { s, q, p, .. } = self.curve(theta)?;
        // Cancel (1-c)q before evaluating P'^2 / (P(1-P)).
        let ratio = if self.c == 0.0 { 1.0 } else { s / p };
        finite((self.a * s) * (self.a * q) * (1.0 - self.c) * ratio)
    }

    fn contribution(&self, theta: f64, passed: bool) -> Result<Posterior, Error> {
        let Curve { s, q, p, z } = self.curve(theta)?;
        let log_tail = -(-z.abs()).exp().ln_1p();
        let (log_density, score, curvature) = if !passed {
            (
                (-self.c).ln_1p() + log_tail - z.max(0.0),
                -self.a * s,
                (self.a * s) * (self.a * q),
            )
        } else if self.c == 0.0 {
            (
                log_tail + z.min(0.0),
                self.a * q,
                (self.a * s) * (self.a * q),
            )
        } else {
            // -d² log P = score * (score - a(q-s)), possibly negative.
            let score = self.a * (1.0 - self.c) * (s / p) * q;
            let log_p = if z >= 0.0 {
                (-(1.0 - self.c) * q).ln_1p()
            } else {
                p.ln()
            };
            (log_p, score, score * (score + self.a * (s - q)))
        };
        Ok(Posterior {
            log_density,
            score,
            curvature,
        })
    }
}

struct Posterior {
    log_density: f64,
    score: f64,
    curvature: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Map {
    pub theta: f64,
    /// Expected Fisher SE, even when observed curvature differs.
    pub se: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Eap {
    pub theta: f64,
    /// Central second moment under the normalized quadrature weights.
    pub variance: f64,
}

#[derive(Default, Debug)]
pub struct Constraints {
    pub max_exposures: Option<usize>,
    pub category_caps: BTreeMap<String, usize>,
}

#[derive(Debug)]
pub enum Decision<'a> {
    Administer(&'a Item),
    TargetReached,
    MaxItems,
    /// No eligible unadministered item remains under the supplied constraints.
    Exhausted,
}

pub struct Cat<'a> {
    bank: BTreeMap<&'a str, &'a Item>,
    answered: BTreeSet<&'a str>,
    counts: BTreeMap<&'a str, usize>,
    history: Vec<(&'a Item, bool)>,
    mean: f64,
    precision: f64,
}

impl<'a> Cat<'a> {
    pub fn new(bank: &'a [Item], mean: f64, sigma: f64) -> Result<Self, Error> {
        let precision = sigma.recip().powi(2);
        if !mean.is_finite()
            || !sigma.is_finite()
            || sigma <= 0.0
            || !precision.is_finite()
            || precision == 0.0
        {
            return Err(Error::InvalidPrior);
        }
        let mut index = BTreeMap::new();
        for item in bank {
            if index.insert(item.item_id.as_str(), item).is_some() {
                return Err(Error::DuplicateId);
            }
        }
        Ok(Self {
            bank: index,
            answered: BTreeSet::new(),
            counts: BTreeMap::new(),
            history: Vec::new(),
            mean,
            precision,
        })
    }

    pub fn record(&mut self, id: &str, passed: bool) -> Result<(), Error> {
        let &item = self.bank.get(id).ok_or(Error::UnknownItem)?;
        if !self.answered.insert(&item.item_id) {
            return Err(Error::AlreadyAnswered);
        }
        *self.counts.entry(&item.category).or_default() += 1;
        self.history.push((item, passed));
        Ok(())
    }

    pub fn administered(&self) -> usize {
        self.history.len()
    }

    pub fn information(&self, theta: f64) -> Result<f64, Error> {
        if !theta.is_finite() {
            return Err(Error::InvalidTheta);
        }
        self.history
            .iter()
            .try_fold(self.precision, |sum, (item, _)| {
                finite(sum + item.information(theta)?)
            })
    }

    fn posterior(&self, theta: f64) -> Result<Posterior, Error> {
        let delta = theta - self.mean;
        let mut value = Posterior {
            log_density: -0.5 * self.precision * delta * delta,
            score: -self.precision * delta,
            curvature: self.precision,
        };
        for &(item, passed) in &self.history {
            let term = item.contribution(theta, passed)?;
            value.log_density += term.log_density;
            value.score += term.score;
            value.curvature += term.curvature;
        }
        finite(value.log_density)?;
        finite(value.score)?;
        finite(value.curvature)?;
        Ok(value)
    }

    fn climb(&self, mut theta: f64) -> Result<(f64, f64), Error> {
        let mut current = self.posterior(theta)?;
        for _ in 0..100 {
            let mut step = if current.curvature > 0.0 {
                current.score / current.curvature
            } else {
                current.score / self.information(theta)?
            };
            if step.abs() <= 1e-10 * (1.0 + theta.abs()) && current.curvature > 0.0 {
                return Ok((theta, current.log_density));
            }
            // Backtrack until the step increases log density, allowing for
            // rounding of the objective close to a stationary point.
            loop {
                let next = theta + step;
                if next == theta || !next.is_finite() {
                    return Err(Error::NoConvergence);
                }
                let candidate = self.posterior(next)?;
                let slack = 8.0 * f64::EPSILON * (1.0 + current.log_density.abs());
                if candidate.log_density + slack
                    >= current.log_density + 1e-4 * step * current.score
                {
                    theta = next;
                    current = candidate;
                    break;
                }
                step *= 0.5;
            }
        }
        Err(Error::NoConvergence)
    }

    /// Damped Newton MAP. A guessed success can make the posterior multimodal.
    /// Search from the prior and each such item's difficulty, keeping the
    /// highest converged mode. This is a multistart approximation in 3PL.
    pub fn map(&self) -> Result<Map, Error> {
        let mut best = None;
        let mut starts: Vec<_> = std::iter::once(self.mean)
            .chain(
                self.history
                    .iter()
                    .filter(|(item, passed)| *passed && item.c > 0.0)
                    .map(|(item, _)| item.b),
            )
            .collect();
        starts.sort_by(f64::total_cmp);
        starts.dedup();
        for start in starts {
            match self.climb(start) {
                Ok((theta, log_p)) => {
                    if best.is_none_or(|(_, old)| log_p > old) {
                        best = Some((theta, log_p));
                    }
                }
                Err(Error::NoConvergence) => continue,
                Err(err) => return Err(err),
            }
        }
        let (theta, _) = best.ok_or(Error::NoConvergence)?;
        Ok(Map {
            theta,
            se: self.information(theta)?.sqrt().recip(),
        })
    }

    /// Composite Simpson integration on [-6, 6]. The common h/3 cancels
    /// during normalization. Subtract the largest log weight before exp.
    pub fn eap(&self) -> Result<Eap, Error> {
        let mut grid = [(0.0, 0.0); 121];
        let mut peak = f64::NEG_INFINITY;
        for (i, node) in grid.iter_mut().enumerate() {
            let x = (i as f64 - 60.0) / 10.0;
            let log_p = self.posterior(x)?.log_density;
            peak = peak.max(log_p);
            *node = (x, log_p);
        }
        let mut mass = 0.0;
        let mut first = 0.0;
        for (i, (x, w)) in grid.iter_mut().enumerate() {
            let coefficient = match i {
                0 | 120 => 1.0,
                _ if i % 2 == 0 => 2.0,
                _ => 4.0,
            };
            *w = coefficient * (*w - peak).exp();
            mass += *w;
            first += *x * *w;
        }
        let theta = first / mass;
        let variance = grid
            .iter()
            .map(|(x, w)| w * (x - theta).powi(2))
            .sum::<f64>()
            / mass;
        Ok(Eap { theta, variance })
    }

    /// Maximize information among eligible items. Equal information keeps
    /// the first ID in ascending lexical order, independent of bank order.
    pub fn next_item(
        &self,
        theta: f64,
        target_se: f64,
        max_items: usize,
        constraints: &Constraints,
    ) -> Result<Decision<'a>, Error> {
        if !target_se.is_finite() || target_se <= 0.0 {
            return Err(Error::InvalidTarget);
        }
        if self.information(theta)?.sqrt().recip() <= target_se {
            return Ok(Decision::TargetReached);
        }
        if self.administered() >= max_items {
            return Ok(Decision::MaxItems);
        }
        let mut best = Decision::Exhausted;
        let mut highest = -1.0;
        for (&id, &item) in &self.bank {
            if self.answered.contains(id)
                || constraints
                    .max_exposures
                    .is_some_and(|cap| item.exposures >= cap)
                || constraints
                    .category_caps
                    .get(&item.category)
                    .is_some_and(|cap| self.counts.get(item.category.as_str()).unwrap_or(&0) >= cap)
            {
                continue;
            }
            let info = item.information(theta)?;
            if info > highest {
                highest = info;
                best = Decision::Administer(item);
            }
        }
        Ok(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bank(n: usize, a: f64, c: f64) -> Vec<Item> {
        (0..n)
            .map(|i| Item::new(i.to_string(), a, 0.0, c).unwrap())
            .collect()
    }

    fn answered(items: &[Item], passes: usize) -> Cat<'_> {
        let mut cat = Cat::new(items, 0.0, 1.0).unwrap();
        for (i, item) in items.iter().enumerate() {
            cat.record(&item.item_id, i < passes).unwrap();
        }
        cat
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-8, "{a} vs {b}");
    }

    #[test]
    fn exact_midpoints() {
        for c in [0.0, 0.2] {
            let item = Item::new("x", 2.0, 1.0, c).unwrap();
            close(item.probability(1.0).unwrap(), (1.0 + c) / 2.0);
            close(item.derivative(1.0).unwrap(), (1.0 - c) / 2.0);
            close(item.information(1.0).unwrap(), (1.0 - c) / (1.0 + c));
        }
    }

    #[test]
    fn finite_differences_for_100_triples() {
        let h = 1e-4;
        for i in 0..100 {
            let a = 0.4 + (i % 10) as f64 * 0.25;
            let b = (i / 10) as f64 * 0.4 - 1.8;
            let c = (i % 5) as f64 * 0.12;
            let item = Item::new("x", a, b, c).unwrap();
            for theta in [-0.75, 0.0, 0.75] {
                let p = |d: f64| item.probability(theta + d * h).unwrap();
                let slope = (p(-2.0) - 8.0 * p(-1.0) + 8.0 * p(1.0) - p(2.0)) / (12.0 * h);
                close(item.derivative(theta).unwrap(), slope);
                close(
                    item.information(theta).unwrap(),
                    slope * slope / (p(0.0) * (1.0 - p(0.0))),
                );
            }
        }
    }

    #[test]
    fn tails_preserve_information() {
        for c in [0.0, 0.2] {
            let item = Item::new("x", 1.0, 0.0, c).unwrap();
            for theta in [-1000.0, 1000.0] {
                assert_eq!(
                    item.probability(theta).unwrap(),
                    if theta < 0.0 { c } else { 1.0 }
                );
                assert_eq!(item.information(theta).unwrap(), 0.0);
                for passed in [true, false] {
                    assert!(item
                        .contribution(theta, passed)
                        .unwrap()
                        .log_density
                        .is_finite());
                }
            }
            close(item.information(50.0).unwrap() / (-50.0_f64).exp(), 1.0 - c);
        }
    }

    #[test]
    fn observed_curvature_and_score_match_log_posterior() {
        let items = bank(5, 1.8, 0.23);
        let cat = answered(&items, 4);
        for x in [-2.0, -0.5, 0.0, 1.0] {
            let h = 1e-5;
            let left = cat.posterior(x - h).unwrap();
            let right = cat.posterior(x + h).unwrap();
            let center = cat.posterior(x).unwrap();
            close(
                center.score,
                (right.log_density - left.log_density) / (2.0 * h),
            );
            close(center.curvature, (left.score - right.score) / (2.0 * h));
        }
    }

    #[test]
    fn prior_only() {
        let cat = Cat::new(&[], 0.5, 0.75).unwrap();
        let map = cat.map().unwrap();
        let eap = cat.eap().unwrap();
        close(map.theta, 0.5);
        close(map.se, 0.75);
        close(eap.theta, 0.5);
        close(eap.variance, 0.75_f64.powi(2));
    }

    #[test]
    fn balanced_test_adds_prior_precision() {
        let items = bank(12, 2.0, 0.0);
        let cat = answered(&items, 6);
        close(cat.map().unwrap().theta, 0.0);
        close(cat.information(0.0).unwrap(), 13.0);
        close(cat.map().unwrap().se, 1.0 / 13.0_f64.sqrt());
    }

    #[test]
    fn informative_test_agreement() {
        for c in [0.0, 0.15] {
            let items = bank(200, 1.2, c);
            let cat = answered(&items, 135);
            let map = cat.map().unwrap();
            let eap = cat.eap().unwrap();
            assert!((map.theta - eap.theta).abs() < 0.01);
            assert!((map.se.powi(2) - eap.variance).abs() < 0.001);
            close(cat.posterior(map.theta).unwrap().score, 0.0);
        }
    }

    fn extreme(passed: bool) {
        for c in [0.0, 0.25] {
            let items = bank(500, 2.0, c);
            let cat = answered(&items, if passed { items.len() } else { 0 });
            let map = cat.map().unwrap();
            let eap = cat.eap().unwrap();
            for x in [map.theta, eap.theta, map.se, eap.variance] {
                assert!(x.is_finite());
            }
            assert_eq!(map.theta > 0.0, passed);
            assert_eq!(eap.theta > 0.0, passed);
            assert!((map.theta - eap.theta).abs() < 0.3);
        }
    }

    #[test]
    fn all_pass() {
        extreme(true);
    }
    #[test]
    fn all_fail() {
        extreme(false);
    }

    #[test]
    fn quadrature_survives_underflow() {
        let items = bank(2000, 1.0, 0.0);
        let eap = answered(&items, 1000).eap().unwrap();
        close(eap.theta, 0.0);
        assert!(eap.variance > 0.0 && eap.variance < 0.01);
    }

    #[test]
    fn guessed_success_can_have_two_modes() {
        let items = [Item::new("x", 20.0, 1.0, 0.1).unwrap()];
        let cat = answered(&items, 1);
        let mode = cat.map().unwrap();
        assert!(mode.theta > 1.0);
        close(cat.posterior(mode.theta).unwrap().score, 0.0);
    }

    #[test]
    fn invalid_items() {
        for a in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(Item::new("", a, 0.0, 0.0).is_err());
        }
        for c in [-0.1, 0.5, 1.0, f64::NAN] {
            assert!(Item::new("", 1.0, 0.0, c).is_err());
        }
        assert!(Item::new("", 1.0, f64::NAN, 0.0).is_err());
    }

    #[test]
    fn invalid_prior_and_ability() {
        for sigma in [0.0, -0.1, f64::NAN, f64::INFINITY] {
            assert!(Cat::new(&[], 0.0, sigma).is_err());
        }
        assert!(Cat::new(&[], f64::NAN, 1.0).is_err());
        let cat = Cat::new(&[], 0.0, 1.0).unwrap();
        assert!(cat.information(f64::NAN).is_err());
        assert!(cat
            .next_item(0.0, f64::NAN, 10, &Constraints::default())
            .is_err());
        assert!(bank(1, 1.0, 0.0)[0].probability(f64::NAN).is_err());
    }

    #[test]
    fn unique_ids_and_atomic_recording() {
        let mut items = bank(2, 1.0, 0.0);
        items[1].item_id = "0".into();
        assert!(matches!(
            Cat::new(&items, 0.0, 1.0),
            Err(Error::DuplicateId)
        ));
        let mut cat = Cat::new(&items[..1], 0.0, 1.0).unwrap();
        cat.record("0", true).unwrap();
        assert_eq!(cat.record("0", false), Err(Error::AlreadyAnswered));
        assert_eq!(cat.record("1", true), Err(Error::UnknownItem));
        assert_eq!(cat.administered(), 1);
    }

    fn selected<'a>(cat: &Cat<'a>, rules: &Constraints) -> &'a str {
        let Decision::Administer(item) = cat.next_item(0.0, 0.1, 10, rules).unwrap() else {
            panic!()
        };
        &item.item_id
    }

    #[test]
    fn maximum_information_then_lexical_id() {
        let mut items = bank(3, 2.0, 0.0);
        items[0].b = 4.0;
        items.reverse();
        let mut cat = Cat::new(&items, 0.0, 1.0).unwrap();
        let rules = Constraints::default();
        assert_eq!(selected(&cat, &rules), "1");
        cat.record("1", true).unwrap();
        assert_eq!(selected(&cat, &rules), "2");
    }

    #[test]
    fn exposure_and_category_limits() {
        let mut items = bank(4, 1.0, 0.0);
        items[0].exposures = 5;
        items[3].category = "math".into();
        let rules = Constraints {
            max_exposures: Some(5),
            category_caps: BTreeMap::from([(String::new(), 1)]),
        };
        let mut cat = Cat::new(&items, 0.0, 1.0).unwrap();
        assert_eq!(selected(&cat, &rules), "1");
        cat.record("1", false).unwrap();
        assert_eq!(selected(&cat, &rules), "3");
        cat.record("3", true).unwrap();
        assert!(matches!(
            cat.next_item(0.0, 0.1, 10, &rules),
            Ok(Decision::Exhausted)
        ));
    }

    #[test]
    fn stopping_boundaries() {
        let items = bank(1, 2.0, 0.0);
        let mut cat = Cat::new(&items, 0.0, 1.0).unwrap();
        let rules = Constraints::default();
        assert!(matches!(
            cat.next_item(0.0, 1.0, 1, &rules),
            Ok(Decision::TargetReached)
        ));
        cat.record("0", true).unwrap();
        assert!(matches!(
            cat.next_item(0.0, 0.1, 1, &rules),
            Ok(Decision::MaxItems)
        ));
        assert!(matches!(
            cat.next_item(0.0, 0.1, 2, &rules),
            Ok(Decision::Exhausted)
        ));
    }

    #[test]
    fn mixed_bank_eap_cat_vs_random() {
        simulate(true);
    }

    #[test]
    fn two_pl_map_cat_vs_random() {
        simulate(false);
    }

    fn simulate(mixed: bool) {
        // Equal-spaced difficulties. Pre-draw one response per person/item
        // so both policies see identical outcomes whenever they overlap.
        // Alternate five-choice and open-answer prompts in the mixed bank.
        let mut items = bank(100, 1.0, 0.2);
        for (i, item) in items.iter_mut().enumerate() {
            if !mixed || i % 2 == 1 {
                item.a = if mixed { 2.0 } else { 2.2 };
                item.c = 0.0;
            }
            item.b = -3.0 + 6.0 * i as f64 / 99.0;
        }
        fn rng(mut state: u64) -> impl FnMut() -> f64 {
            move || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                (state >> 11) as f64 / (1_u64 << 53) as f64
            }
        }
        let mut response_draw = rng(42);
        let mut shuffle_draw = rng(12345);
        let mut prompts = [0; 2];
        let mut squared = [0.0; 2];
        let mut at_stop = [0.0; 2];
        for person in 0..200 {
            let truth = -2.5 + 5.0 * person as f64 / 199.0;
            let responses: Vec<_> = items
                .iter()
                .map(|item| response_draw() < item.probability(truth).unwrap())
                .collect();
            let mut order: Vec<_> = (0..100).collect();
            for i in (1..100).rev() {
                order.swap(i, (shuffle_draw() * (i + 1) as f64) as usize);
            }
            for policy in 0..2 {
                let mut cat = Cat::new(&items, 0.0, 1.5).unwrap();
                loop {
                    let theta = if mixed {
                        cat.eap().unwrap().theta
                    } else {
                        cat.map().unwrap().theta
                    };
                    let se = cat.information(theta).unwrap().sqrt().recip();
                    if cat.administered() == 5 {
                        squared[policy] += (theta - truth).powi(2);
                    }
                    if se <= 0.35 {
                        assert!(cat.administered() >= 5);
                        prompts[policy] += cat.administered();
                        at_stop[policy] += (theta - truth).powi(2);
                        break;
                    }
                    assert!(cat.administered() < 100, "target missed for {truth}");
                    let i = if policy == 0 {
                        let Decision::Administer(item) = cat
                            .next_item(theta, 0.35, 100, &Constraints::default())
                            .unwrap()
                        else {
                            panic!()
                        };
                        item.item_id.parse::<usize>().unwrap()
                    } else {
                        order[cat.administered()]
                    };
                    cat.record(&items[i].item_id, responses[i]).unwrap();
                }
            }
        }
        let rmse = squared.map(|sum| (sum / 200.0).sqrt());
        let stopped = at_stop.map(|sum| (sum / 200.0).sqrt());
        eprintln!(
            "CAT vs random: 5-item RMSE {rmse:?}, stopping RMSE {stopped:?}, prompts {prompts:?}"
        );
        // Compare accuracy on the same budget in both banks. Equal Fisher
        // SE does not in general imply a strict ordering of realized RMSE.
        assert!(rmse[0] < rmse[1]);
        if mixed {
            assert!(stopped[0] < stopped[1]);
        }
        assert!(100 * prompts[0] <= 65 * prompts[1]);
    }
}
