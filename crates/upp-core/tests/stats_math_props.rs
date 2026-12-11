// SPDX-License-Identifier: Apache-2.0
use upp_core::stats_math::{
    bradley_terry_fit, clopper_pearson_interval, evaluate_sprt, pass_at_k, wilson_interval,
    SprtDecision, StatsError,
};

struct Xoshiro256StarStar([u64; 4]);

impl Xoshiro256StarStar {
    fn next(&mut self) -> u64 {
        let s = &mut self.0;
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

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }
}

fn close(got: f64, expected: f64, tol: f64) {
    assert!(
        (got - expected).abs() <= tol,
        "got {got:.17e}, expected {expected:.17e} ± {tol:e}"
    );
}

#[test]
fn interval_reference_values() {
    // Independent scipy.stats beta quantiles and binomtest.proportion_ci.
    for (k, n, level, lo, hi) in [
        (1, 10, 0.95, 0.0025285785444617865, 0.4450161170281954),
        (99, 100, 0.99, 0.9280423175983636, 0.9999498758380223),
        (123, 10000, 0.999, 0.00898915984599688, 0.016360893304024553),
        (
            2_000_000_000,
            4_000_000_000,
            0.95,
            0.4999845049995246,
            0.5000154950004754,
        ),
        (
            17,
            u32::MAX,
            0.95,
            2.305751312277747e-9,
            6.337335051471472e-9,
        ),
        (
            5,
            1000,
            1.0 - f64::EPSILON / 2.0,
            1.4644942222477098e-6,
            0.051317807331727236,
        ),
        (9990, 10000, 0.001, 0.998932775306987, 0.9990335491959655),
    ] {
        let (l, h) = clopper_pearson_interval(k, n, level).unwrap();
        close(l, lo, 1e-10);
        close(h, hi, 1e-10);
    }
    for (cc, lo, hi) in [
        (false, 0.10779126740630102, 0.6032218525388546),
        (true, 0.08094782420999447, 0.6463292764888312),
    ] {
        let (l, h) = wilson_interval(3, 10, 0.95, cc).unwrap();
        close(l, lo, 1e-13);
        close(h, hi, 1e-13);
    }
}

fn choose(n: u32, k: u32) -> u64 {
    (1..=k.min(n - k)).fold(1, |v, j| v * u64::from(n - j + 1) / u64::from(j))
}

#[test]
fn exact_binomial_tail_equations_and_coverage() {
    // 324 distinct (k,n) pairs. Evaluate both one-sided coverage limits at
    // every interior endpoint, where coverage jumps as accepted counts change.
    for n in 1..=24 {
        let intervals: Vec<_> = (0..=n)
            .map(|k| clopper_pearson_interval(k, n, 0.95).unwrap())
            .collect();
        let pmf = |k: u32, p: f64| {
            choose(n, k) as f64 * p.powi(k as i32) * (1.0 - p).powi((n - k) as i32)
        };
        for (k, &(lo, hi)) in intervals.iter().enumerate() {
            if k > 0 {
                close((k as u32..=n).map(|j| pmf(j, lo)).sum(), 0.025, 5e-14);
            }
            if k < n as usize {
                close((0..=k as u32).map(|j| pmf(j, hi)).sum(), 0.025, 5e-14);
            }
            for p in [lo, hi].into_iter().filter(|&p| p > 0.0 && p < 1.0) {
                for from_left in [true, false] {
                    let coverage: f64 = intervals
                        .iter()
                        .zip(0..=n)
                        .filter(|&(&(l, h), _)| {
                            if from_left {
                                l < p && p <= h
                            } else {
                                l <= p && p < h
                            }
                        })
                        .map(|(_, j)| pmf(j, p))
                        .sum();
                    assert!(
                        coverage >= 0.95 - 1e-13,
                        "coverage {coverage} at n={n}, p={p}"
                    );
                }
            }
        }
    }
}

#[test]
fn interval_symmetry_order_and_continuity_correction() {
    for n in [1, 2, 7, 30, 61] {
        let mut previous = [(0.0, 0.0); 3];
        for k in 0..=n {
            let bounds = |k| {
                [
                    wilson_interval(k, n, 0.9, false).unwrap(),
                    wilson_interval(k, n, 0.9, true).unwrap(),
                    clopper_pearson_interval(k, n, 0.9).unwrap(),
                ]
            };
            let row = bounds(k);
            assert!(row[1].0 <= row[0].0 && row[1].1 >= row[0].1);
            for ((&(l, h), (ml, mh)), prev) in row.iter().zip(bounds(n - k)).zip(&mut previous) {
                close(l, 1.0 - mh, 3e-15);
                close(h, 1.0 - ml, 3e-15);
                assert!(0.0 <= l && l <= h && h <= 1.0);
                assert!(l >= prev.0 && h >= prev.1);
                *prev = (l, h);
            }
        }
    }
}

#[test]
fn pass_at_k_matches_combinations_and_is_unbiased() {
    for n in 1..=24 {
        for k in 0..=n {
            let p = 0.17_f64;
            let mut average = 0.0;
            for c in 0..=n {
                let estimate = pass_at_k(n.into(), c.into(), k.into()).unwrap();
                let miss = if k > n - c { 0 } else { choose(n - c, k) };
                close(estimate, 1.0 - miss as f64 / choose(n, k) as f64, 2e-15);
                average += estimate
                    * choose(n, c) as f64
                    * p.powi(c as i32)
                    * (1.0 - p).powi((n - c) as i32);
            }
            close(average, 1.0 - (1.0 - p).powi(k as i32), 4e-15);
        }
    }
}

#[test]
fn pass_at_k_large_population() {
    let mut rng = Xoshiro256StarStar([11, 23, 37, 43]);
    for _ in 0..1000 {
        let n = 1 + rng.next() % 5000;
        let c = rng.next() % n;
        let k = rng.next() % n;
        let value = pass_at_k(n, c, k).unwrap();
        assert!((0.0..=1.0).contains(&value));
        assert!(value <= pass_at_k(n, c + 1, k).unwrap() + 1e-15);
        assert!(value <= pass_at_k(n, c, k + 1).unwrap() + 1e-15);
        close(value, pass_at_k(n, k, c).unwrap(), 0.0);
    }
    close(pass_at_k(5000, 1, 900).unwrap(), 0.18, 1e-16);
    close(
        pass_at_k(10000, 2, 500).unwrap(),
        1.0 - 9500.0 * 9499.0 / (10000.0 * 9999.0),
        2e-16,
    );
    close(
        pass_at_k(u64::MAX, 1, 1).unwrap(),
        1.0 / u64::MAX as f64,
        1e-34,
    );
    assert_eq!(pass_at_k(10000, 9999, 500), Ok(1.0));
    assert_eq!(pass_at_k(0, 0, 0), Ok(0.0));
    assert_eq!(pass_at_k(5, 0, 6), Err(StatsError::InvalidCounts));
}

#[test]
fn bradley_terry_recovers_synthetic_strengths() {
    let strength = [1_u64, 2, 4, 8, 13];
    let n = strength.len();
    let mut wins = vec![vec![0; n]; n];
    for i in 0..n {
        for j in i + 1..n {
            // After Laplace smoothing every pair has exactly its specified odds.
            let exposure = 3 + (i + j) as u64;
            wins[i][j] = exposure * strength[i] - 1;
            wins[j][i] = exposure * strength[j] - 1;
        }
    }
    let fit = bradley_terry_fit(&wins).unwrap();
    close(fit.ratings.iter().sum(), 0.0, 1e-10);
    for i in 0..n {
        assert!(fit.standard_errors[i].is_finite() && fit.standard_errors[i] > 0.0);
        for j in 0..n {
            close(
                fit.win_probabilities[i][j],
                strength[i] as f64 / (strength[i] + strength[j]) as f64,
                2e-12,
            );
            close(
                fit.ratings[i] - fit.ratings[j],
                400.0 * (strength[i] as f64 / strength[j] as f64).log10(),
                2e-8,
            );
        }
    }
}

#[test]
fn bradley_terry_disconnected_undefeated_and_information_scaling() {
    let wins = vec![
        vec![0, 1000, 0, 0, 0],
        vec![0; 5],
        vec![0, 0, 0, 25, 0],
        vec![0, 0, 11, 0, 0],
        vec![0; 5],
    ];
    let fit = bradley_terry_fit(&wins).unwrap();
    let reverse: Vec<Vec<_>> = wins
        .iter()
        .rev()
        .map(|row| row.iter().copied().rev().collect())
        .collect();
    let permuted = bradley_terry_fit(&reverse).unwrap();
    for i in 0..5 {
        close(fit.ratings[i], permuted.ratings[4 - i], 2e-8);
        close(
            fit.standard_errors[i],
            permuted.standard_errors[4 - i],
            1e-8,
        );
        for j in 0..5 {
            close(
                fit.win_probabilities[i][j] + fit.win_probabilities[j][i],
                1.0,
                2e-15,
            );
        }
    }
    // Multiplying every effective observation count by four divides SE by two.
    let scaled: Vec<Vec<_>> = wins
        .iter()
        .enumerate()
        .map(|(i, row)| {
            row.iter()
                .enumerate()
                .map(|(j, &w)| if i == j { 0 } else { 4 * (w + 1) - 1 })
                .collect()
        })
        .collect();
    let scaled = bradley_terry_fit(&scaled).unwrap();
    for i in 0..5 {
        close(
            2.0 * scaled.standard_errors[i],
            fit.standard_errors[i],
            2e-9,
        );
    }
    let tied = bradley_terry_fit(&[vec![0; 3], vec![0; 3], vec![0; 3]]).unwrap();
    assert_eq!(tied.ratings, vec![0.0; 3]);
    // Balanced K3 has edge information 1/2, L⁺ = (2/3)(I - 11ᵀ/3).
    for se in tied.standard_errors {
        close(se, 400.0 / std::f64::consts::LN_10 * 2.0 / 3.0, 1e-11);
    }
}

#[test]
fn sprt_seeded_type_i_and_type_ii_errors() {
    let mut rng = Xoshiro256StarStar([1, 2, 3, 4]);
    for (p, wrong) in [
        (0.25, SprtDecision::RejectH0),
        (0.75, SprtDecision::AcceptH0),
    ] {
        let mut errors = 0;
        let mut total_samples = 0;
        for _ in 0..2000 {
            let mut k = 0;
            for n in 1..=1000 {
                k += u32::from(rng.unit() < p);
                let result = evaluate_sprt(k, n, 0.25, 0.75, 0.05, 0.05).unwrap();
                if result.decision != SprtDecision::Continue {
                    errors += usize::from(result.decision == wrong);
                    total_samples += n;
                    break;
                }
                assert!(n < 1000, "walk failed to terminate");
            }
        }
        assert!(errors <= 100, "{errors}/2000 exceeds 5%");
        // Exact gambler's ruin error is 1/(1+3³) in either direction.
        close(errors as f64 / 2000.0, 1.0 / 28.0, 0.015);
        let expected = evaluate_sprt(0, 0, 0.25, 0.75, 0.05, 0.05)
            .unwrap()
            .expected_remaining_samples(p)
            .unwrap();
        close(f64::from(total_samples) / 2000.0, expected, 0.35);
    }
}

#[test]
fn sprt_asymmetric_likelihood_and_stopping_recurrence() {
    let state = |k, n| evaluate_sprt(k, n, 0.17, 0.57, 0.025, 0.10).unwrap();
    let result = state(2, 7);
    close(
        result.log_likelihood_ratio,
        2.0 * (0.57_f64 / 0.17).ln() + 5.0 * (0.43_f64 / 0.83).ln(),
        3e-15,
    );
    let p = 0.42;
    let mean = |k, n| state(k, n).expected_remaining_samples(p).unwrap();
    close(
        mean(2, 7),
        1.0 + p * mean(3, 8) + (1.0 - p) * mean(2, 8),
        1e-9,
    );
    assert_eq!(state(0, 10).decision, SprtDecision::AcceptH0);
    assert_eq!(state(8, 8).decision, SprtDecision::AcceptH1);
    assert_eq!(mean(8, 8), 0.0);
}

#[test]
fn adversarial_inputs_return_finite_results_or_errors() {
    for level in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0, 1.0] {
        assert!(wilson_interval(0, 0, level, false).is_err());
        assert!(clopper_pearson_interval(0, 0, level).is_err());
        assert!(evaluate_sprt(0, 0, level, 0.8, 0.05, 0.05).is_err());
    }
    for f in [clopper_pearson_interval, |k, n, c| {
        wilson_interval(k, n, c, true)
    }] {
        assert_eq!(f(0, 0, 0.95), Ok((0.0, 1.0)));
        assert!(f(2, 1, 0.95).is_err());
        for k in [0, 1, u32::MAX / 2, u32::MAX - 1, u32::MAX] {
            for level in [f64::MIN_POSITIVE, 1.0 - f64::EPSILON / 2.0] {
                let (l, h) = f(k, u32::MAX, level).unwrap();
                assert!(0.0 <= l && l <= h && h <= 1.0, "{k}, {level}: [{l},{h}]");
            }
        }
    }
    assert!(pass_at_k(1, 2, 0).is_err());
    for matrix in [
        vec![],
        vec![vec![1]],
        vec![vec![]],
        vec![vec![0, 1], vec![0]],
    ] {
        assert!(bradley_terry_fit(&matrix).is_err());
    }
    let one = bradley_terry_fit(&[vec![0]]).unwrap();
    assert_eq!((one.ratings, one.standard_errors), (vec![0.0], vec![0.0]));
    let extreme = bradley_terry_fit(&[vec![0, u64::MAX], vec![0, 0]]).unwrap();
    assert!(extreme
        .ratings
        .iter()
        .chain(&extreme.standard_errors)
        .all(|x| x.is_finite()));
    assert!(evaluate_sprt(4, 3, 0.3, 0.7, 0.05, 0.05).is_err());
    for (p0, p1, a, b) in [
        (0.0, 0.8, 0.1, 0.1),
        (0.5, 0.4, 0.1, 0.1),
        (0.4, 0.5, 0.5, 0.5),
        (0.4, 0.5, f64::NAN, 0.1),
    ] {
        assert!(evaluate_sprt(0, 0, p0, p1, a, b).is_err());
    }
    let s = evaluate_sprt(u32::MAX, u32::MAX, f64::from_bits(1), 0.99, 0.01, 0.01).unwrap();
    assert!(s.log_likelihood_ratio.is_finite());
    assert!(s.expected_remaining_samples(f64::NAN).is_err());
    assert_eq!(s.expected_remaining_samples(0.4), Ok(0.0));
}
