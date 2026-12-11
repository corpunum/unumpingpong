// SPDX-License-Identifier: Apache-2.0
use std::collections::HashSet;
use upp_core::matchmaking_math::*;
#[path = "common/xoshiro.rs"]
mod xoshiro;
use xoshiro::Xoshiro256StarStar;

fn rating(mu: f64, sigma: f64) -> SkillRating {
    SkillRating::new(mu, sigma).unwrap()
}

fn close(got: f64, expected: f64, tolerance: f64) {
    assert!(
        (got - expected).abs() <= tolerance,
        "{got:.17e} vs {expected:.17e}, tolerance {tolerance:e}"
    );
}

#[test]
fn analytical_equal_players_and_ternary_probabilities() {
    let a = rating(25.0, 1.0);
    assert_eq!(a.conservative_estimate(), 22.0);
    let half_normal_mean = (2.0 / std::f64::consts::PI).sqrt();
    let (winner, loser) = update_head_to_head(a, a, Outcome::Win, 1.0, 0.0).unwrap();
    close(winner.mu(), 25.0 + half_normal_mean / 2.0, 1e-14);
    close(loser.mu(), 25.0 - half_normal_mean / 2.0, 1e-14);
    close(
        winner.sigma(),
        (1.0 - 0.25 * half_normal_mean.powi(2)).sqrt(),
        2e-16,
    );
    assert_eq!(winner.sigma(), loser.sigma());
    let p = outcome_probabilities(a, a, 1.0, 1.0).unwrap();
    close(p.win, 0.3085375387259869, 2e-16);
    assert_eq!(p.win, p.loss);
    close(p.draw, 0.38292492254802624, 2e-16);
    assert_eq!(p.draw, draw_probability(a, a, 1.0, 1.0).unwrap());
    assert_eq!(draw_probability(a, a, 1.0, 0.0), Ok(0.0));
    close(
        draw_quality(a, a, 1.0).unwrap(),
        1.0 / 2.0_f64.sqrt(),
        2e-16,
    );
}

#[test]
fn upset_at_minus_thirty_and_rare_draw() {
    let a = rating(-60.0, 1.0);
    let b = rating(0.0, 1.0);
    let p = outcome_probabilities(a, b, 1.0, 0.0).unwrap();
    close(p.win / 4.906713927148187e-198, 1.0, 4e-13);
    let (a1, b1) = update_head_to_head(a, b, Outcome::Win, 1.0, 0.0).unwrap();
    close(b1.mu(), -30.033259667433676 / 2.0, 5e-14);
    close(a1.sigma().powi(2), 1.0 - 0.25 * 0.9988962284881099, 2e-15);
    let a = rating(-60.2, 1.0);
    let p = outcome_probabilities(a, b, 1.0, 0.2).unwrap();
    close(p.draw / 4.894871012362077e-198, 1.0, 4e-13);
    let (a1, b1) = update_head_to_head(a, b, Outcome::Draw, 1.0, 0.2).unwrap();
    close(b1.mu(), -30.032776307243488 / 2.0, 5e-14);
    close(a1.sigma().powi(2), 1.0 - 0.25 * 0.9989929931365967, 2e-15);

    // Event probability underflows, but its conditional moments still exist.
    for outcome in [Outcome::Win, Outcome::Draw, Outcome::Loss] {
        let (x, y) = update_head_to_head(rating(-2000.0, 1.0), b, outcome, 1.0, 0.2).unwrap();
        assert!(x.mu().is_finite() && y.mu().is_finite());
        assert!(x.sigma() > 0.0 && x.sigma() <= 1.0);
    }
}

#[test]
fn outcome_symmetry_total_probability_and_total_variance() {
    let mut rng = Xoshiro256StarStar([11, 23, 37, 43]);
    for _ in 0..500 {
        let a = rating(4.0 * rng.unit(), 0.3 + 2.0 * rng.unit());
        let b = rating(4.0 * rng.unit(), 0.3 + 2.0 * rng.unit());
        let beta = 0.8 + rng.unit();
        let margin = 0.01 + rng.unit();
        let p = outcome_probabilities(a, b, beta, margin).unwrap();
        let reverse = outcome_probabilities(b, a, beta, margin).unwrap();
        close(p.win + p.draw + p.loss, 1.0, 8e-16);
        assert!(p.draw >= 0.0 && p.win == reverse.loss && p.draw == reverse.draw);
        let (mut mean, mut variance) = (0.0, 0.0);
        for (prob, outcome, opposite) in [
            (p.win, Outcome::Win, Outcome::Loss),
            (p.draw, Outcome::Draw, Outcome::Draw),
            (p.loss, Outcome::Loss, Outcome::Win),
        ] {
            let (x, y) = update_head_to_head(a, b, outcome, beta, margin).unwrap();
            let (ry, rx) = update_head_to_head(b, a, opposite, beta, margin).unwrap();
            assert_eq!((x, y), (rx, ry));
            assert!(x.sigma() < a.sigma() && y.sigma() < b.sigma());
            mean += prob * x.mu();
            variance += prob * (x.sigma().powi(2) + (x.mu() - a.mu()).powi(2));
        }
        close(mean, a.mu(), 5e-15);
        close(variance, a.sigma().powi(2), 1e-14);
    }
}

#[test]
fn gaussian_performance_leagues_recover_order_in_200_matches() {
    for seed in [11, 23, 37, 43] {
        let mut rng = Xoshiro256StarStar([seed, 131, 197, 271]);
        let truth = [1.0, -3.0, 3.0, -1.0];
        let mut players = [rating(0.0, 3.0); 4];
        let mut counts = [0; 3];
        for _ in 0..200 {
            let i = (rng.next() % 4) as usize;
            let j = (i + 1 + (rng.next() % 3) as usize) % 4;
            // Box–Muller draw for the independent performance difference at beta=1.
            let noise = (-4.0 * (1.0 - rng.unit()).ln()).sqrt()
                * (std::f64::consts::TAU * rng.unit()).cos();
            let gap = truth[i] - truth[j] + noise;
            let outcome = if gap > 0.4 {
                Outcome::Win
            } else if gap < -0.4 {
                Outcome::Loss
            } else {
                Outcome::Draw
            };
            counts[outcome as usize] += 1;
            let (x, y) = update_head_to_head(players[i], players[j], outcome, 1.0, 0.4).unwrap();
            assert!(x.sigma() < players[i].sigma() && y.sigma() < players[j].sigma());
            players[i] = x;
            players[j] = y;
        }
        assert!(counts.into_iter().all(|n| n > 0));
        for i in 0..4 {
            for j in 0..4 {
                assert_eq!(
                    players[i].mu() < players[j].mu(),
                    truth[i] < truth[j],
                    "seed {seed}"
                );
            }
        }
    }
}

#[test]
fn mutual_information_matches_independent_entropy_integrals() {
    // At unit noise-to-skill ratio and zero margin, P(win|D)=Phi(Z) is
    // uniform, so E[H(win|D)] = 1/2 nat. Other rows use SciPy adaptive
    // integration of H(Y)-E[H(Y|D)] with splits at the draw thresholds.
    for (gap, sa, sb, beta, margin, expected) in [
        (0.0, 1.0, 1.0, 1.0, 0.0, std::f64::consts::LN_2 - 0.5),
        (2.3, 0.8, 2.1, 1.3, 0.7, 0.2409225452388345),
        (0.0, 1.0, 1.0, 0.00001, 0.7, 1.0939276299831404),
        (0.0, 1.0, 1.0, 0.00001, 0.0, 0.6931399740882506),
        (0.0, 0.3, 0.1, 3.0, 0.2, 0.0018264593540487928),
    ] {
        let (a, b) = (rating(gap, sa), rating(0.0, sb));
        close(
            information_gain(a, b, beta, margin).unwrap(),
            expected,
            2e-13,
        );
        close(
            information_gain(b, a, beta, margin).unwrap(),
            expected,
            2e-13,
        );
    }
    assert!(information_gain(rating(0.0, 1e-9), rating(0.0, 1e-9), 1.0, 0.0).unwrap() < 1e-17);
}

#[test]
fn next_pair_targets_uncertainty_and_respects_history_and_ties() {
    let low = rating(0.0, 0.1);
    let high = rating(0.0, 3.0);
    let players = [low, low, high, high];
    assert!(draw_quality(low, low, 1.0).unwrap() > draw_quality(high, high, 1.0).unwrap());
    assert_eq!(
        select_next_match(&players, &[], 1.0, 0.5).unwrap(),
        Some((2, 3))
    );
    assert_eq!(
        select_next_match(&players, &[(3, 2)], 1.0, 0.5).unwrap(),
        Some((0, 2))
    );
    assert_eq!(
        select_next_match(&[low, low], &[(0, 1)], 1.0, 0.5).unwrap(),
        None
    );
    assert_eq!(select_next_match(&[], &[], 1.0, 0.5).unwrap(), None);
}

#[test]
fn swiss_skill_proximity_rounds_and_greedy_counterexample() {
    // The closest middle pair strands the two extremes in a poor match.
    let players = [0.0, 1.0, 1.1, 2.1].map(|m| rating(m, 1.0));
    let first = swiss_round_pairings(&players, &[], 1.0).unwrap();
    assert_eq!(first, [(0, 1), (2, 3)]);
    let mut seen: HashSet<_> = first.into_iter().collect();
    for _ in 0..2 {
        let history: Vec<_> = seen.iter().map(|&(i, j)| (j, i)).collect();
        let round = swiss_round_pairings(&players, &history, 1.0).unwrap();
        assert_eq!(round.len(), 2);
        for pair in round {
            assert!(seen.insert(pair));
        }
    }
    assert_eq!(seen.len(), 6);
    let exhausted: Vec<_> = seen.into_iter().collect();
    assert!(swiss_round_pairings(&players, &exhausted, 1.0)
        .unwrap()
        .is_empty());
    assert_eq!(
        swiss_round_pairings(&[players[0]; 33], &[], 1.0).unwrap(),
        (0..32).step_by(2).map(|i| (i, i + 1)).collect::<Vec<_>>()
    );
}

#[test]
fn swiss_global_optimum_for_every_five_player_history() {
    let players = [
        rating(-1.0, 0.7),
        rating(2.0, 0.2),
        rating(1.2, 1.5),
        rating(1.0, 0.4),
        rating(2.1, 1.7),
    ];
    let edges: Vec<_> = (0..5)
        .flat_map(|i| (i + 1..5).map(move |j| (i, j)))
        .collect();
    let weight = |(i, j): (usize, usize)| draw_quality(players[i], players[j], 1.0).unwrap();
    for mask in 0..1 << edges.len() {
        let played: Vec<_> = edges
            .iter()
            .enumerate()
            .filter(|(k, _)| mask & (1 << k) != 0)
            .map(|(_, e)| *e)
            .collect();
        let mut best = (0, 0.0);
        // Independent enumeration of zero, one, or two disjoint edges.
        for &(i, j) in &edges {
            if played.contains(&(i, j)) {
                continue;
            }
            if best.0 == 0 || (best.0 == 1 && weight((i, j)) > best.1) {
                best = (1, weight((i, j)));
            }
            for &(k, l) in &edges {
                if [i, j].contains(&k) || [i, j].contains(&l) || played.contains(&(k, l)) {
                    continue;
                }
                let candidate = (2, weight((i, j)) + weight((k, l)));
                if candidate > best {
                    best = candidate;
                }
            }
        }
        let round = swiss_round_pairings(&players, &played, 1.0).unwrap();
        assert_eq!(round.len(), best.0);
        let mut used = HashSet::new();
        for &(i, j) in &round {
            assert!(used.insert(i) && used.insert(j) && !played.contains(&(i, j)));
        }
        close(round.iter().copied().map(weight).sum(), best.1, 1e-15);
    }
}

#[test]
fn capital_and_both_confidence_bounds_match_direct_betting_products() {
    let alpha = 0.05;
    let scores = [0.42; 64];
    // For this constant stream the regularized plug-in stays at its cap.
    let product = |m| {
        let delta: f64 = 0.75 * (0.42 - m);
        ((1.0 + delta).powi(64) + (1.0 - delta).powi(64)) * 0.5
    };
    let result = evaluate_e_process(&scores, 0.6, alpha).unwrap();
    close(result.e_value / product(0.6), 1.0, 1e-14);
    assert!(result.lower < 0.42 && result.upper > 0.42);
    for bound in [result.lower, result.upper] {
        close(product(bound) * alpha, 1.0, 2e-14);
    }
    for k in 0..=100 {
        let m = f64::from(k) / 100.0;
        assert_eq!(
            product(m) < 1.0 / alpha,
            (result.lower..=result.upper).contains(&m)
        );
    }
    for x in [0.0, 0.5, 1.0] {
        let empty = evaluate_e_process(&[], x, alpha).unwrap();
        assert_eq!((empty.lower, empty.upper, empty.e_value), (0.0, 1.0, 1.0));
        let one = evaluate_e_process(&[0.3], x, alpha).unwrap();
        assert_eq!(one, empty);
        let many = evaluate_e_process(&[x; 1024], x, alpha).unwrap();
        assert!(many.lower <= x && x <= many.upper && many.upper - many.lower < 0.02);
        close(many.e_value, 1.0, 0.0);
    }
}

#[test]
fn martingale_conditional_expectation_for_bounded_scores_after_adaptation() {
    let m = 0.35;
    let mut rng = Xoshiro256StarStar([59, 71, 83, 97]);
    let mut state = BettingConfidenceSequence::new(m, 0.05).unwrap();
    let mut scores = Vec::new();
    for _ in 0..200 {
        // Draw support can depend on the past, conditional mean is always m.
        let (lo, hi) = if scores.last().is_some_and(|&x| x > m) {
            (0.1, 0.95)
        } else {
            (0.0, 0.7)
        };
        let p = (m - lo) / (hi - lo);
        let mut left = state.clone();
        let mut right = state.clone();
        left.push(lo).unwrap();
        right.push(hi).unwrap();
        close(
            ((1.0 - p) * left.e_value() + p * right.e_value()) / state.e_value(),
            1.0,
            4e-15,
        );
        let high = rng.unit() < p;
        scores.push(if high { hi } else { lo });
        state = if high { right } else { left };
    }
    let batch = evaluate_e_process(&scores, m, 0.05).unwrap();
    assert_eq!(state.interval(), (batch.lower, batch.upper));
    assert_eq!(state.e_value(), batch.e_value);
    for bound in [batch.lower, batch.upper] {
        close(
            evaluate_e_process(&scores, bound, 0.05)
                .unwrap()
                .log_e_value,
            20.0_f64.ln(),
            4e-13,
        );
    }
}

#[test]
fn ville_type_i_error_over_1000_optionally_stopped_trajectories() {
    let alpha: f64 = 0.05;
    let mut rng = Xoshiro256StarStar([1, 2, 3, 4]);
    let mut rejected = 0;
    for _ in 0..1000 {
        let mut state = BettingConfidenceSequence::new(0.5, alpha).unwrap();
        for _ in 0..512 {
            state.push(f64::from(rng.unit() < 0.5)).unwrap();
            if state.log_e_value() >= -alpha.ln() {
                let (lo, hi) = state.interval();
                assert!(0.5 < lo || 0.5 > hi);
                rejected += 1;
                break;
            }
        }
    }
    eprintln!("Ville first crossings: {rejected}/1000 at alpha={alpha}, horizon=512");
    assert!(rejected > 0 && rejected <= 50, "{rejected}/1000");
}

#[test]
fn log_capital_and_interval_survive_long_extreme_streams() {
    let mut state = BettingConfidenceSequence::new(0.0, 0.05).unwrap();
    for _ in 0..2000 {
        state.push(1.0).unwrap();
    }
    assert!(state.log_e_value() > 1000.0);
    assert_eq!(state.e_value(), f64::MAX);
    let (lo, hi) = state.interval();
    assert!(lo > 0.99 && hi == 1.0);
    let tiny_alpha = evaluate_e_process(&[0.25; 32], 0.5, f64::from_bits(1)).unwrap();
    assert_eq!((tiny_alpha.lower, tiny_alpha.upper), (0.0, 1.0));
}

#[test]
fn invalid_inputs_are_atomic_and_extremes_return_finite_values_or_errors() {
    let a = rating(1.0, 1.0);
    for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0] {
        assert!(SkillRating::new(0.0, invalid).is_err());
        assert!(update_head_to_head(a, a, Outcome::Win, invalid, 0.0).is_err());
        assert!(BettingConfidenceSequence::new(0.5, invalid).is_err());
    }
    assert!(BettingConfidenceSequence::new(0.5, 1.0).is_err());
    assert!(SkillRating::new(f64::NAN, 1.0).is_err());
    assert!(update_head_to_head(a, a, Outcome::Draw, 1.0, 0.0).is_err());
    let mut process = BettingConfidenceSequence::new(0.5, 0.05).unwrap();
    for _ in 0..32 {
        process.push(0.9).unwrap();
    }
    let before = (process.interval(), process.e_value());
    for x in [f64::NAN, f64::INFINITY, -1.0, 1.01] {
        assert!(process.push(x).is_err());
        assert!(BettingConfidenceSequence::new(x, 0.05).is_err());
    }
    assert_eq!((process.interval(), process.e_value()), before);
    for pair in [(0, 0), (0, 2), (usize::MAX, 0)] {
        assert!(select_next_match(&[a, a], &[pair], 1.0, 0.1).is_err());
        assert!(swiss_round_pairings(&[a, a], &[pair], 1.0).is_err());
    }
    for beta in [f64::from_bits(1), 1e-150, 1.0, 1e150, f64::MAX] {
        for margin in [0.0, f64::from_bits(1), 1.0, 1e200, f64::MAX] {
            for b in [rating(1.0, 1e-150), rating(-1e200, 1e150), rating(0.0, 1.0)] {
                if let Ok(p) = outcome_probabilities(a, b, beta, margin) {
                    assert!([p.win, p.draw, p.loss]
                        .iter()
                        .all(|p| (0.0..=1.0).contains(p)));
                    close(p.win + p.draw + p.loss, 1.0, 8e-16);
                }
                if let Ok(gain) = information_gain(a, b, beta, margin) {
                    assert!(gain.is_finite() && gain >= 0.0 && gain <= 3.0_f64.ln() + 1e-15);
                }
                for o in [Outcome::Win, Outcome::Draw, Outcome::Loss] {
                    if let Ok((x, y)) = update_head_to_head(a, b, o, beta, margin) {
                        assert!(x.mu().is_finite() && y.mu().is_finite());
                        assert!(x.sigma() > 0.0 && x.sigma() <= a.sigma());
                        assert!(y.sigma() > 0.0 && y.sigma() <= b.sigma());
                    }
                }
            }
        }
    }
}
