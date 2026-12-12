// SPDX-License-Identifier: Apache-2.0
//! Multi-judge rank aggregation, rubric reliability and longitudinal calibration.
//!
//! Candidate and judge indices are zero-based. Rankings run from best to worst.
//! On a partial ballot, an omission provides no evidence about that candidate.
//! Higher scores are better. The engine uses normalized scores in [0, 1] so
//! its item dispersion, golden errors and drift thresholds share one scale.
//!
//! ```
//! use upp_core::rubric_adjudication_consensus::*;
//!
//! let ballots = [
//!     Ballot::from_scores(&[Some(0.9), Some(0.2), Some(0.2)], 2.)?,
//!     Ballot { weight: 1., groups: vec![vec![2], vec![1]] },
//! ];
//! let votes = pairwise_matrix(3, &ballots, TiePolicy::Half)?;
//! let result = kemeny_exact(&votes)?;
//! assert_eq!(result.ranking, [0, 2, 1]);
//! assert_eq!(result.distance, 1.);
//! # Ok::<(), Error>(())
//! ```
//!
//! [`AdjudicationEngine`] freezes the active weights at the start of a round.
//! Leave-one-out and golden diagnostics can only affect subsequent rounds.

use serde::{Deserialize, Serialize};
use std::fmt;

pub type Matrix = Vec<Vec<f64>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidSize,
    InvalidValue,
    InvalidConfig,
    InvalidBallot,
    TooLarge,
    NumericalLimit,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSize => "empty input or mismatched dimensions",
            Self::InvalidValue => "nonfinite or out-of-range data",
            Self::InvalidConfig => "invalid adjudication parameter",
            Self::InvalidBallot => "empty rank group, duplicate or invalid candidate",
            Self::TooLarge => "majority component exceeds the exact solver limit",
            Self::NumericalLimit => "calculation exceeds floating-point range",
        })
    }
}
impl std::error::Error for Error {}

fn finite(value: f64) -> Result<f64, Error> {
    value
        .is_finite()
        .then_some(value)
        .ok_or(Error::NumericalLimit)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ballot {
    pub weight: f64,
    /// Equal ranks share a group. An empty list is an abstention.
    pub groups: Vec<Vec<usize>>,
}

fn valid_weight(w: f64) -> bool {
    w.is_finite() && w >= 0.
}

impl Ballot {
    /// Convert a sparse scorecard to a weak order. Equal scores share a rank.
    pub fn from_scores(scores: &[Option<f64>], weight: f64) -> Result<Self, Error> {
        if scores.is_empty() {
            return Err(Error::InvalidSize);
        }
        if !valid_weight(weight) || scores.iter().flatten().any(|s| !s.is_finite()) {
            return Err(Error::InvalidValue);
        }
        let mut order: Vec<_> = (0..scores.len()).filter(|&i| scores[i].is_some()).collect();
        order.sort_by(|&a, &b| scores[b].partial_cmp(&scores[a]).unwrap());
        Ok(Self {
            weight,
            groups: group_ties(&order, scores),
        })
    }

    fn positions(&self, n: usize) -> Vec<Option<usize>> {
        let mut positions = vec![None; n];
        for (rank, group) in self.groups.iter().enumerate() {
            for &i in group {
                positions[i] = Some(rank);
            }
        }
        positions
    }
}

fn group_ties<T: PartialEq>(ranking: &[usize], scores: &[T]) -> Vec<Vec<usize>> {
    ranking
        .chunk_by(|&a, &b| scores[a] == scores[b])
        .map(<[_]>::to_vec)
        .collect()
}

fn validate_ballots(n: usize, ballots: &[Ballot]) -> Result<(), Error> {
    if n == 0
        || ballots.is_empty()
        || n.checked_mul(n)
            .is_none_or(|len| len > isize::MAX as usize / 8)
    {
        return Err(Error::InvalidSize);
    }
    let mut seen = vec![false; n];
    for ballot in ballots {
        if !valid_weight(ballot.weight) {
            return Err(Error::InvalidValue);
        }
        seen.fill(false);
        for group in &ballot.groups {
            if group.is_empty() {
                return Err(Error::InvalidBallot);
            }
            for &i in group {
                if i >= n || std::mem::replace(&mut seen[i], true) {
                    return Err(Error::InvalidBallot);
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TiePolicy {
    /// Add half the judge weight in both directions for explicitly tied pairs.
    Half,
    /// Count only strict preferences.
    Ignore,
}

/// Entry `[a][b]` is the weighted support for placing a before b.
pub fn pairwise_matrix(n: usize, ballots: &[Ballot], ties: TiePolicy) -> Result<Matrix, Error> {
    validate_ballots(n, ballots)?;
    let ranks: Vec<_> = ballots.iter().map(|b| b.positions(n)).collect();
    tally(ballots, &ranks, ties, None)
}

// Sum before rounding, including when a judge is removed. Subtraction
// from an already rounded tournament can erase the remaining evidence.
fn tally(
    ballots: &[Ballot],
    ranks: &[Vec<Option<usize>>],
    ties: TiePolicy,
    skip: Option<usize>,
) -> Result<Matrix, Error> {
    let n = ranks[0].len();
    // Work in half units, since halving a subnormal weight individually
    // can round away an entire group's contribution.
    let weights: Vec<_> = ballots
        .iter()
        .map(|b| {
            let w = Total::new(b.weight, 0);
            (w + w, w)
        })
        .collect();
    let mut m = vec![vec![0.; n]; n];
    for a in 0..n {
        for b in 0..a {
            let (mut ab, mut ba) = (Total::ZERO, Total::ZERO);
            for (j, rank) in ranks.iter().enumerate() {
                if skip == Some(j) || ballots[j].weight == 0. {
                    continue;
                }
                if let (Some(x), Some(y)) = (rank[a], rank[b]) {
                    if x < y {
                        ab = ab + weights[j].0;
                    } else if x > y {
                        ba = ba + weights[j].0;
                    } else if ties == TiePolicy::Half {
                        let half = weights[j].1;
                        ab = ab + half;
                        ba = ba + half;
                    }
                }
            }
            m[a][b] = ab.value(-1, false)?;
            m[b][a] = ba.value(-1, false)?;
        }
    }
    Ok(m)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BordaRule {
    Standard,
    Dowdall,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BordaReport {
    pub scores: Vec<f64>,
    pub ranking: Vec<usize>,
    /// Score ties are displayed by increasing candidate index.
    pub groups: Vec<Vec<usize>>,
}

/// A ballot listing m candidates awards m−1 through 0 points, or 1/rank
/// under Dowdall. A tie shares the mean of the occupied positions.
pub fn weighted_borda(n: usize, ballots: &[Ballot], rule: BordaRule) -> Result<BordaReport, Error> {
    validate_ballots(n, ballots)?;
    let mut sums = vec![Total::ZERO; n];
    for ballot in ballots {
        let m: usize = ballot.groups.iter().map(Vec::len).sum();
        let mut start = 0;
        for group in &ballot.groups {
            let end = start + group.len();
            let points = (start..end)
                .map(|pos| match rule {
                    BordaRule::Standard => (m - pos - 1) as f64,
                    BordaRule::Dowdall => 1. / (pos + 1) as f64,
                })
                .sum::<f64>()
                / group.len() as f64;
            let contribution = Total::new(finite(ballot.weight * points)?, 0);
            for &i in group {
                sums[i] = sums[i] + contribution;
            }
            start = end;
        }
    }
    let mut ranking: Vec<_> = (0..n).collect();
    ranking.sort_by(|&a, &b| sums[b].cmp(&sums[a]));
    let groups = group_ties(&ranking, &sums);
    let scores = sums
        .into_iter()
        .map(|s| s.value(0, false))
        .collect::<Result<_, _>>()?;
    Ok(BordaReport {
        scores,
        ranking,
        groups,
    })
}

fn check_matrix(m: &[Vec<f64>]) -> Result<(), Error> {
    if m.is_empty() || m.iter().any(|r| r.len() != m.len()) {
        return Err(Error::InvalidSize);
    }
    if m.iter()
        .enumerate()
        .any(|(i, r)| r[i] != 0. || !r.iter().copied().all(valid_weight))
    {
        return Err(Error::InvalidValue);
    }
    Ok(())
}

/// Maximum weak-majority SCC size for the exact search.
pub const EXACT_LIMIT: usize = 14;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchStats {
    pub component_sizes: Vec<usize>,
    /// Distinct nonempty suffix subproblems actually expanded.
    pub nodes_explored: u64,
    pub pruned: u64,
    pub incumbent_improvements: u64,
    pub memo_hits: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KemenyReport {
    pub ranking: Vec<usize>,
    pub distance: f64,
    /// Sum of the smaller entry of each unordered pair.
    pub lower_bound: f64,
    pub gap_upper_bound: f64,
    pub exact: bool,
    /// None for heuristic results or when the product exceeds u64.
    pub optimal_count: Option<u64>,
    /// Extra loss of the next distinct permutation. Zero for co-optima.
    /// Undefined for one candidate and for heuristic results.
    pub margin: Option<f64>,
    pub proof: SearchStats,
}

// Every finite matrix entry is an integer times 2^-1074. An epsilon in
// branch pruning or tie counting can change the winner. Accumulate exact
// unsigned costs, most significant word first. Two words usually suffice
// after removing a common power of two within an SCC. 34 words cover the
// full binary64 range plus the carry from any addressable dense matrix.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Cost<const W: usize>([u64; W]);

type Total = Cost<34>;

fn shift(x: f64) -> usize {
    ((x.to_bits() >> 52) as usize).saturating_sub(1)
}

impl<const W: usize> Cost<W> {
    const ZERO: Self = Self([0; W]);

    fn new(x: f64, base: usize) -> Self {
        if x == 0. {
            return Self::ZERO;
        }
        let bits = x.to_bits();
        let hidden = u64::from(bits >> 52 != 0) << 52;
        let significand = bits & ((1 << 52) - 1) | hidden;
        let offset = shift(x) - base;
        let i = W - 1 - offset / 64;
        let mut words = [0; W];
        words[i] = significand << (offset % 64);
        if offset % 64 != 0 && i > 0 {
            words[i - 1] = significand >> (64 - offset % 64);
        }
        Self(words)
    }

    // Round once, to nearest even for reported distances, upward for a
    // certified upper bound. The leading 53 bits span at most two words.
    fn value(self, base: isize, upward: bool) -> Result<f64, Error> {
        let Some(i) = self.0.iter().position(|&w| w != 0) else {
            return Ok(0.);
        };
        let bit = 63 - self.0[i].leading_zeros() as usize;
        let top = base + ((W - 1 - i) * 64 + bit) as isize;
        if top < 52 {
            if base == -1 {
                let units = self.0[i];
                let round = units & 1 != 0 && (upward || units & 2 != 0);
                return Ok(f64::from_bits((units >> 1) + u64::from(round)));
            }
            return Ok(f64::from_bits(self.0[i] << base));
        }
        if top > 2097 {
            return Err(Error::NumericalLimit);
        }
        let head =
            (u128::from(self.0[i]) << 64) | u128::from(self.0.get(i + 1).copied().unwrap_or(0));
        let mantissa = (head >> (bit + 12)) as u64;
        let half = 1u128 << (bit + 11);
        let tail = head & (2 * half - 1);
        let sticky = self.0.iter().skip(i + 2).any(|&v| v != 0);
        let round = if upward {
            tail != 0 || sticky
        } else {
            tail > half || (tail == half && (sticky || mantissa & 1 == 1))
        };
        finite(f64::from_bits(
            (((top - 52) as u64) << 52) + mantissa + u64::from(round),
        ))
    }
}

impl<const W: usize> std::ops::Add for Cost<W> {
    type Output = Self;

    fn add(mut self, rhs: Self) -> Self {
        let mut carry = 0;
        for i in (0..W).rev() {
            let word = u128::from(self.0[i]) + u128::from(rhs.0[i]) + carry;
            self.0[i] = word as u64;
            carry = word >> 64;
        }
        debug_assert_eq!(carry, 0);
        self
    }
}

impl<const W: usize> std::ops::Sub for Cost<W> {
    type Output = Self;

    fn sub(mut self, rhs: Self) -> Self {
        let mut borrow = 0;
        for i in (0..W).rev() {
            let word = i128::from(self.0[i]) - i128::from(rhs.0[i]) - borrow;
            self.0[i] = word as u64;
            borrow = i128::from(word < 0);
        }
        debug_assert_eq!(borrow, 0);
        self
    }
}

fn objective(m: &[Vec<f64>], order: &[usize]) -> Total {
    let mut cost = Total::ZERO;
    for (i, &a) in order.iter().enumerate() {
        for &b in &order[i + 1..] {
            cost = cost + Total::new(m[b][a], 0);
        }
    }
    cost
}

/// Weighted Kendall disagreement over a full permutation of the candidates.
pub fn kemeny_distance(m: &[Vec<f64>], ranking: &[usize]) -> Result<f64, Error> {
    check_matrix(m)?;
    let mut seen = vec![false; m.len()];
    if ranking.len() != m.len()
        || ranking
            .iter()
            .any(|&i| i >= m.len() || std::mem::replace(&mut seen[i], true))
    {
        return Err(Error::InvalidBallot);
    }
    objective(m, ranking).value(0, false)
}

// The weak majority graph has both arcs on an exact tie. Between SCCs
// every edge points strictly forward. Hence every vertex in an earlier
// component has fewer strict losses than every vertex in a later one.
// In loss order, a cut is an SCC boundary iff no arc crosses it backwards.
fn components(m: &[Vec<f64>]) -> Vec<Vec<usize>> {
    let mut order: Vec<_> = (0..m.len()).collect();
    order.sort_by_cached_key(|&a| (0..m.len()).filter(|&b| m[b][a] > m[a][b]).count());
    let mut result = Vec::new();
    let (mut start, mut end) = (0, 0);
    for (i, &a) in order.iter().enumerate() {
        for j in (end + 1..order.len()).rev() {
            let b = order[j];
            if m[b][a] >= m[a][b] {
                end = j;
                break;
            }
        }
        if i >= end {
            let mut part = order[start..=i].to_vec();
            part.sort_unstable();
            result.push(part);
            start = i + 1;
            end = start;
        }
    }
    result
}

// A strict adjacent improvement never changes any other pair. Each pair
// can therefore swap at most once in this pass.
fn warm_start(m: &[Vec<f64>], part: &[usize]) -> Vec<usize> {
    let mut borda = part.to_vec();
    let mut copeland = part.to_vec();
    let mut scores = vec![0.; m.len()];
    let mut wins = vec![0isize; m.len()];
    for &a in part {
        for &b in part {
            scores[a] += m[a][b];
            wins[a] += isize::from(m[a][b] > m[b][a]) - isize::from(m[a][b] < m[b][a]);
        }
    }
    borda.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    copeland.sort_by_key(|&a| -wins[a]);
    for order in [&mut borda, &mut copeland] {
        for i in 1..order.len() {
            for j in (1..=i).rev() {
                let (a, b) = (order[j - 1], order[j]);
                if m[a][b] >= m[b][a] {
                    break;
                }
                order.swap(j - 1, j);
            }
        }
    }
    if objective(m, &borda) <= objective(m, &copeland) {
        borda
    } else {
        copeland
    }
}

// Evaluate all 2-cut reversals and single-element 3-cut relocations in
// quadratic time per pass. Check each accepted move against the exact
// objective, so rounded gain estimates can never worsen the incumbent.
fn local_search(m: &[Vec<f64>], part: &[usize]) -> Vec<usize> {
    let mut order = warm_start(m, part);
    let mut cost = objective(m, &order);
    for _ in 0..32 {
        let mut best = 0.;
        let mut movement = (0, 0, 0);
        let mut right = vec![0.; part.len()];
        for i in (0..part.len()).rev() {
            let mut left = 0.;
            let mut reverse = 0.;
            for j in i + 1..part.len() {
                let (a, b) = (order[i], order[j]);
                let gain = m[b][a] - m[a][b];
                left += gain;
                right[j] += gain;
                reverse += right[j];
                for (kind, gain) in [reverse, left, right[j]].into_iter().enumerate() {
                    if gain > best {
                        best = gain;
                        movement = (i, j, kind);
                    }
                }
            }
        }
        if best == 0. {
            break;
        }
        let mut trial = order.clone();
        let (i, j, kind) = movement;
        match kind {
            0 => trial[i..=j].reverse(),
            1 => trial[i..=j].rotate_left(1),
            _ => trial[i..=j].rotate_right(1),
        }
        let next = objective(m, &trial);
        if next >= cost {
            break;
        }
        cost = next;
        order = trial;
    }
    order
}

fn members(mut mask: usize) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(i)
    })
}

#[derive(Clone, Copy)]
struct Suffix<const W: usize> {
    best: Cost<W>,
    second: Option<Cost<W>>,
    first: usize,
    count: u64,
}

struct Search<'a, const W: usize> {
    // Candidate indices here follow the warm start. Each pair already paid
    // its minimum, leaving only the excess for putting a before b.
    ids: &'a [usize],
    excess: Vec<Vec<Cost<W>>>,
    triangles: Vec<(Cost<W>, usize)>,
    bounds: Vec<Option<Cost<W>>>,
    memo: Vec<Option<Suffix<W>>>,
    stats: &'a mut SearchStats,
}

impl<const W: usize> Search<'_, W> {
    // Every strict directed triangle must lose at least its cheapest arc.
    // Greedily pack edge-disjoint triangles, allowing shared vertices.
    fn bound(&mut self, mask: usize) -> Cost<W> {
        if let Some(value) = self.bounds[mask] {
            return value;
        }
        let mut used = [0; EXACT_LIMIT];
        let mut value = Cost::ZERO;
        for &(cost, triple) in &self.triangles {
            if triple & mask == triple && members(triple).all(|a| used[a] & triple == 0) {
                for a in members(triple) {
                    used[a] |= triple ^ (1 << a);
                }
                value = value + cost;
            }
        }
        self.bounds[mask] = Some(value);
        value
    }

    fn first_cost(&self, a: usize, rest: usize) -> Cost<W> {
        members(rest).fold(Cost::ZERO, |s, b| s + self.excess[a][b])
    }

    // The projected warm order and its cheapest adjacent swap give two
    // feasible permutations. Bound the runner-up too, so pruning preserves
    // both the multiplicity and the margin certificate.
    fn search(&mut self, mask: usize) -> Suffix<W> {
        if let Some(solution) = self.memo[mask] {
            self.stats.memo_hits += 1;
            return solution;
        }
        self.stats.nodes_explored += 1;
        let mut warm = Cost::ZERO;
        let mut swap = None;
        let mut rest = mask;
        for a in members(mask) {
            rest ^= 1 << a;
            warm = warm + self.first_cost(a, rest);
            if let Some(b) = members(rest).next() {
                let extra = self.excess[b][a];
                swap = Some(swap.map_or(extra, |old: Cost<W>| old.min(extra)));
            }
        }
        let mut cutoff = warm + swap.unwrap_or(Cost::ZERO);
        let mut solution = Suffix {
            best: warm,
            second: None,
            first: 0,
            count: 0,
        };
        for a in members(mask) {
            let rest = mask ^ (1 << a);
            let edge = self.first_cost(a, rest);
            if edge > cutoff || edge + self.bound(rest) > cutoff {
                self.stats.pruned += 1;
                continue;
            }
            let child = self.search(rest);
            let cost = edge + child.best;
            let mut runner = child.second.map(|s| edge + s);
            if solution.count == 0 || cost < solution.best {
                if cost < solution.best {
                    self.stats.incumbent_improvements += 1;
                }
                if solution.count != 0 {
                    runner = Some(runner.map_or(solution.best, |x| x.min(solution.best)));
                }
                solution = Suffix {
                    best: cost,
                    second: runner,
                    first: a,
                    count: child.count,
                };
            } else if cost == solution.best {
                solution.count += child.count;
                solution.second = Some(cost);
                if self.ids[a] < self.ids[solution.first] {
                    solution.first = a;
                }
            } else {
                solution.second = Some(solution.second.map_or(cost, |x| x.min(cost)));
            }
            if let Some(second) = solution.second {
                cutoff = cutoff.min(second);
            }
        }
        debug_assert_ne!(solution.count, 0);
        self.memo[mask] = Some(solution);
        solution
    }
}

struct Block {
    order: Vec<usize>,
    count: u64,
    margin: f64,
}

fn solve_block<const W: usize>(
    m: &[Vec<f64>],
    ids: &[usize],
    base: usize,
    stats: &mut SearchStats,
) -> Result<Block, Error> {
    let n = ids.len();
    let mut excess = vec![vec![Cost::<W>::ZERO; n]; n];
    for (i, &a) in ids.iter().enumerate() {
        for (j, &b) in ids.iter().enumerate() {
            if m[b][a] > m[a][b] {
                excess[i][j] = Cost::new(m[b][a], base) - Cost::new(m[a][b], base);
            }
        }
    }
    let mut triangles = Vec::new();
    for a in 0..n {
        for b in a + 1..n {
            for c in a + 1..n {
                let loss = excess[a][b].min(excess[b][c]).min(excess[c][a]);
                if loss > Cost::ZERO {
                    triangles.push((loss, (1 << a) | (1 << b) | (1 << c)));
                }
            }
        }
    }
    triangles.sort_unstable_by(|a, b| b.cmp(a));
    let mut search = Search {
        ids,
        excess,
        triangles,
        stats,
        bounds: vec![None; 1 << n],
        memo: vec![None; 1 << n],
    };
    search.memo[0] = Some(Suffix {
        best: Cost::ZERO,
        second: None,
        first: 0,
        count: 1,
    });
    let mut mask = (1 << n) - 1;
    let optimum = search.search(mask);
    let mut order = Vec::with_capacity(n);
    while mask != 0 {
        let a = search.memo[mask].unwrap().first;
        order.push(ids[a]);
        mask ^= 1 << a;
    }
    let margin = (optimum.second.unwrap() - optimum.best).value(base as isize, false)?;
    Ok(Block {
        order,
        count: optimum.count,
        margin,
    })
}

fn exact_block(m: &[Vec<f64>], part: &[usize], stats: &mut SearchStats) -> Result<Block, Error> {
    let ids = warm_start(m, part);
    let mut base = shift(f64::MAX);
    let mut high = 0;
    for &a in part {
        for &b in part {
            if m[a][b] > 0. {
                base = base.min(shift(m[a][b]));
                high = high.max(shift(m[a][b]));
            }
        }
    }
    // At most 91 pairs, each with a 53-bit significand.
    if high.saturating_sub(base) <= 64 {
        solve_block::<2>(m, &ids, base, stats)
    } else {
        solve_block::<34>(m, &ids, 0, stats)
    }
}

/// Exact branch-and-bound with memoized suffixes. Every optimum respects
/// the strict dominance cuts between weak-majority SCCs. Ties are resolved
/// lexicographically. Returns [`Error::TooLarge`] if an SCC exceeds 14.
pub fn kemeny_exact(m: &[Vec<f64>]) -> Result<KemenyReport, Error> {
    solve_exact(m, true)
}

fn solve_exact(m: &[Vec<f64>], decompose: bool) -> Result<KemenyReport, Error> {
    check_matrix(m)?;
    let parts = if decompose {
        components(m)
    } else {
        vec![(0..m.len()).collect()]
    };
    if parts.iter().any(|part| part.len() > EXACT_LIMIT) {
        return Err(Error::TooLarge);
    }
    aggregate(m, parts, true)
}

/// Deterministic Borda/Copeland, adjacent swaps and bounded 2-opt/3-opt
/// search. The gap bound is the cost above the pairwise minimum, rounded
/// upward. This path makes no claim about multiplicity or uniqueness.
pub fn kemeny_heuristic(m: &[Vec<f64>]) -> Result<KemenyReport, Error> {
    check_matrix(m)?;
    aggregate(m, components(m), false)
}

fn aggregate(m: &[Vec<f64>], parts: Vec<Vec<usize>>, exact: bool) -> Result<KemenyReport, Error> {
    let mut proof = SearchStats::default();
    let mut ranking: Vec<usize> = Vec::with_capacity(m.len());
    let mut optimal_count = exact.then_some(1u64);
    let mut margin = f64::INFINITY;
    for part in parts {
        proof.component_sizes.push(part.len());
        let order = if part.len() == 1 {
            part
        } else if exact {
            let block = exact_block(m, &part, &mut proof)?;
            optimal_count = optimal_count.and_then(|n| n.checked_mul(block.count));
            margin = margin.min(block.margin);
            block.order
        } else {
            local_search(m, &part)
        };
        // Any runner-up either changes an internal order (paying at
        // least its margin) or inverts some adjacent SCC boundary. A
        // single swap attains each such boundary cost.
        if let Some(&a) = ranking.last() {
            let b = order[0];
            margin = margin.min(m[a][b] - m[b][a]);
        }
        ranking.extend(order);
    }
    let distance = objective(m, &ranking);
    let mut lower = Total::ZERO;
    for (a, row) in m.iter().enumerate() {
        for (b, &value) in row[..a].iter().enumerate() {
            lower = lower + Total::new(value.min(m[b][a]), 0);
        }
    }
    Ok(KemenyReport {
        ranking,
        proof,
        exact,
        optimal_count,
        margin: (exact && m.len() > 1).then_some(margin),
        distance: distance.value(0, false)?,
        lower_bound: lower.value(0, false)?,
        gap_upper_bound: if exact {
            0.
        } else {
            (distance - lower).value(0, true)?
        },
    })
}

/// Difference function for Krippendorff's alpha. Ordinal distances use
/// marginal frequencies. Ratio data must be nonnegative with a true zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Metric {
    Nominal,
    Ordinal,
    Interval,
    Ratio,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BootstrapConfig {
    /// Zero disables resampling. Otherwise draw at least two samples.
    pub samples: usize,
    /// Two-sided coverage probability, strictly between zero and one.
    pub confidence: f64,
    pub seed: u64,
}

impl Default for BootstrapConfig {
    fn default() -> Self {
        Self {
            samples: 500,
            confidence: 0.95,
            seed: 0,
        }
    }
}

impl BootstrapConfig {
    pub fn validate(&self) -> Result<(), Error> {
        if self.samples == 1 || !(0. < self.confidence && self.confidence < 1.) {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AlphaReport {
    pub pairable_units: usize,
    pub pairable_ratings: usize,
    /// Both disagreements are absent if no unit received two ratings.
    pub observed_disagreement: Option<f64>,
    pub expected_disagreement: Option<f64>,
    /// Undefined when expected disagreement is absent or zero.
    pub alpha: Option<f64>,
    /// Number of resamples with defined alpha. At least two yield an interval.
    pub valid_samples: usize,
    pub alpha_ci_low: Option<f64>,
    pub alpha_ci_high: Option<f64>,
}

// Sparse category counts per unit. The indices refer to sorted distinct values.
struct RatingUnit {
    counts: Vec<(usize, f64)>,
    size: usize,
}

// One triangle of the coincidence sum, before dividing by m - 1.
// Within a category the difference is zero. For squared distances use
// sum_{i<j} w_i w_j (x_i-x_j)^2 = (sum w_i) * weighted central sum of squares.
// This avoids quadratic work for continuous interval scores.
fn pair_mass(groups: &[(usize, f64)], levels: &[f64], metric: Metric) -> f64 {
    let (mut total, mut mass, mut mean) = (0., 0., 0.);
    for (pos, &(i, w)) in groups.iter().enumerate() {
        match metric {
            Metric::Nominal => mass += w * total,
            Metric::Ordinal | Metric::Interval => {
                let x = levels[i] - levels[groups[0].0];
                let delta = x - mean;
                mass += w * total / (total + w) * delta * delta;
                mean += w / (total + w) * delta;
            }
            Metric::Ratio => {
                // Earlier categories are strictly smaller, so y > 0.
                // Divide through by y to avoid overflow in x + y.
                let y = levels[i];
                for &(j, v) in &groups[..pos] {
                    let x = levels[j];
                    let d = ((y - x) / y) / (1. + x / y);
                    mass += w * v * d * d;
                }
            }
        }
        total += w;
    }
    match metric {
        Metric::Ordinal | Metric::Interval => total * mass,
        _ => mass,
    }
}

fn alpha_sample(
    units: &[RatingUnit],
    draw: &[usize],
    values: &[f64],
    metric: Metric,
) -> Result<AlphaReport, Error> {
    let mut marginal: Vec<_> = (0..values.len()).map(|i| (i, 0.)).collect();
    let mut ratings = 0;
    for &u in draw {
        ratings += units[u].size;
        for &(i, count) in &units[u].counts {
            marginal[i].1 += count;
        }
    }
    marginal.retain(|&(_, count)| count > 0.);
    // The ordinal distance is the difference of the midpoints of the
    // categories in the sorted pool of pairable observations in this draw.
    let mut midpoints;
    let levels = if metric == Metric::Ordinal {
        midpoints = vec![0.; values.len()];
        let mut prefix = 0.;
        for &(i, count) in &marginal {
            midpoints[i] = prefix + count * 0.5;
            prefix += count;
        }
        &midpoints
    } else {
        values
    };

    // Stream each unit's contribution to o_ck * delta_ck^2. The two
    // triangles are symmetric and every diagonal term contributes zero.
    let mut observed = 0.;
    for &u in draw {
        let row = &units[u];
        observed += pair_mass(&row.counts, levels, metric) / (row.size - 1) as f64;
    }
    let n = ratings as f64;
    let observed = finite(2. / n * observed)?;
    let expected = finite(2. / n / (n - 1.) * pair_mass(&marginal, levels, metric))?;
    let alpha = if expected > 0. {
        Some(finite(1. - observed / expected)?)
    } else if marginal.len() > 1 {
        return Err(Error::NumericalLimit);
    } else {
        None
    };
    Ok(AlphaReport {
        pairable_units: draw.len(),
        pairable_ratings: ratings,
        observed_disagreement: Some(observed),
        expected_disagreement: Some(expected),
        alpha,
        ..Default::default()
    })
}

// SplitMix64 with rejection of the incomplete residue block.
fn bootstrap_index(seed: &mut u64, n: usize) -> usize {
    let n = n as u64;
    loop {
        *seed = seed.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = *seed;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^= x >> 31;
        if x >= n.wrapping_neg() % n {
            return (x % n) as usize;
        }
    }
}

/// Krippendorff's alpha for a rectangular unit-by-judge matrix. Each
/// available rating on a unit with at least two ratings has unit weight.
/// Resample whole pairable units with replacement for a percentile interval,
/// omitting draws with zero expected disagreement. Endpoints use linear
/// interpolation between order statistics at indices p * (valid_samples - 1).
///
/// See Krippendorff, *Computing Krippendorff’s Alpha-Reliability* (2011),
/// sections C–D, for the coincidence matrix and difference functions.
pub fn krippendorff_alpha(
    units: &[Vec<Option<f64>>],
    metric: Metric,
    bootstrap: BootstrapConfig,
) -> Result<AlphaReport, Error> {
    bootstrap.validate()?;
    let judges = units.first().ok_or(Error::InvalidSize)?.len();
    if judges == 0 || units.iter().any(|row| row.len() != judges) {
        return Err(Error::InvalidSize);
    }
    if units
        .iter()
        .flatten()
        .flatten()
        .any(|&x| !x.is_finite() || (metric == Metric::Ratio && x < 0.))
    {
        return Err(Error::InvalidValue);
    }
    let mut values: Vec<_> = units
        .iter()
        .filter(|row| row.iter().flatten().count() >= 2)
        .flatten()
        .flatten()
        .copied()
        .collect();
    if values.is_empty() {
        return Ok(AlphaReport::default());
    }
    values.sort_unstable_by(f64::total_cmp);
    values.dedup();

    let mut rows = Vec::new();
    for row in units {
        let mut ratings: Vec<_> = row.iter().flatten().copied().collect();
        if ratings.len() < 2 {
            continue;
        }
        ratings.sort_unstable_by(f64::total_cmp);
        let counts = ratings
            .chunk_by(|x, y| x == y)
            .map(|group| {
                let i = values.partition_point(|&v| v < group[0]);
                (i, group.len() as f64)
            })
            .collect();
        rows.push(RatingUnit {
            counts,
            size: ratings.len(),
        });
    }

    let mut draw: Vec<_> = (0..rows.len()).collect();
    let mut report = alpha_sample(&rows, &draw, &values, metric)?;
    if report.alpha.is_none() || bootstrap.samples == 0 {
        return Ok(report);
    }
    let mut seed = bootstrap.seed;
    let mut estimates = Vec::new();
    estimates
        .try_reserve_exact(bootstrap.samples)
        .map_err(|_| Error::InvalidConfig)?;
    for _ in 0..bootstrap.samples {
        draw.fill_with(|| bootstrap_index(&mut seed, rows.len()));
        if let Some(alpha) = alpha_sample(&rows, &draw, &values, metric)?.alpha {
            estimates.push(alpha);
        }
    }
    report.valid_samples = estimates.len();
    if estimates.len() >= 2 {
        estimates.sort_unstable_by(f64::total_cmp);
        let quantile = |p: f64| {
            let index = p * (estimates.len() - 1) as f64;
            let lo = estimates[index.floor() as usize];
            lo + index.fract() * (estimates[index.ceil() as usize] - lo)
        };
        let tail = (1. - bootstrap.confidence) * 0.5;
        report.alpha_ci_low = Some(quantile(tail));
        report.alpha_ci_high = Some(quantile(1. - tail));
    }
    Ok(report)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    AcceptConsensus,
    SoftReview,
    HardEscalateArbitrator,
    InsufficientCoverage,
}

/// Coverage and escalation thresholds for scores in [0, 1].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EscalationPolicy {
    /// Minimum number of items each covered by at least min_ratings judges.
    pub min_units: usize,
    pub min_ratings: usize,
    /// Inclusive lower alpha thresholds.
    pub accept_alpha: f64,
    pub review_alpha: f64,
    /// Inclusive population variance thresholds, in squared score units.
    pub review_variance: f64,
    pub hard_variance: f64,
    /// Each extreme band [0, width] and [1 - width, 1] must contain at
    /// least this fraction of ratings to trigger the split-panel rule.
    pub pole_width: f64,
    pub min_pole_fraction: f64,
}

impl Default for EscalationPolicy {
    fn default() -> Self {
        Self {
            min_units: 2,
            min_ratings: 2,
            accept_alpha: 0.8,
            review_alpha: 0.667,
            review_variance: 0.04,
            hard_variance: 0.125,
            pole_width: 0.2,
            min_pole_fraction: 0.25,
        }
    }
}

impl EscalationPolicy {
    pub fn validate(&self) -> Result<(), Error> {
        if self.min_units == 0
            || self.min_ratings < 2
            || !(-1. <= self.review_alpha
                && self.review_alpha <= self.accept_alpha
                && self.accept_alpha <= 1.)
            || !(0. < self.review_variance
                && self.review_variance <= self.hard_variance
                && self.hard_variance <= 0.25)
            || !(0.0..0.5).contains(&self.pole_width)
            || !(0. < self.min_pole_fraction && self.min_pole_fraction <= 0.5)
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }

    fn classify(&self, alpha: Option<f64>, covered: usize) -> Decision {
        match alpha {
            None => Decision::InsufficientCoverage,
            Some(_) if covered < self.min_units => Decision::InsufficientCoverage,
            Some(a) if a >= self.accept_alpha => Decision::AcceptConsensus,
            Some(a) if a >= self.review_alpha => Decision::SoftReview,
            Some(_) => Decision::HardEscalateArbitrator,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemReport {
    pub ratings: usize,
    /// Population variance among present ratings. Requires two ratings.
    pub variance: Option<f64>,
    pub bimodal: bool,
    pub decision: Decision,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CriterionReport {
    pub reliability: AlphaReport,
    pub decision: Decision,
    pub items: Vec<ItemReport>,
}

/// Classify a normalized criterion by alpha and coverage. Each item
/// inherits the criterion decision. A split panel or high variance can
/// escalate individual items even when the criterion as a whole passes.
pub fn assess_criterion(
    units: &[Vec<Option<f64>>],
    metric: Metric,
    bootstrap: BootstrapConfig,
    policy: EscalationPolicy,
) -> Result<CriterionReport, Error> {
    policy.validate()?;
    if units
        .iter()
        .flatten()
        .flatten()
        .any(|x| !(0.0..=1.).contains(x))
    {
        return Err(Error::InvalidValue);
    }
    let reliability = krippendorff_alpha(units, metric, bootstrap)?;
    let covered = units
        .iter()
        .filter(|row| row.iter().flatten().count() >= policy.min_ratings)
        .count();
    let decision = policy.classify(reliability.alpha, covered);
    let mut items = Vec::with_capacity(units.len());
    for row in units {
        let scores = row.iter().flatten().copied();
        let ratings = scores.clone().count();
        let variance = (ratings >= 2).then(|| {
            let mean = scores.clone().sum::<f64>() / ratings as f64;
            scores.clone().map(|x| (x - mean).powi(2)).sum::<f64>() / ratings as f64
        });
        let required = policy.min_pole_fraction * ratings as f64;
        let bimodal = ratings >= 2
            && scores.clone().filter(|&x| x <= policy.pole_width).count() as f64 >= required
            && scores.filter(|&x| x >= 1. - policy.pole_width).count() as f64 >= required;
        let action = if ratings < policy.min_ratings || decision == Decision::InsufficientCoverage {
            Decision::InsufficientCoverage
        } else if bimodal || variance.is_some_and(|v| v >= policy.hard_variance) {
            Decision::HardEscalateArbitrator
        } else if decision == Decision::AcceptConsensus
            && variance.is_some_and(|v| v >= policy.review_variance)
        {
            Decision::SoftReview
        } else {
            decision
        };
        items.push(ItemReport {
            ratings,
            variance,
            bimodal,
            decision: action,
        });
    }
    Ok(CriterionReport {
        reliability,
        decision,
        items,
    })
}
/// Control limits operate on normalized scores. A persistent shift above
/// `cusum_slack` accumulates evidence even when below the EWMA limit.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DriftConfig {
    pub window: usize,
    /// Maximum absolute error counted as an accurate golden rating.
    pub anchor_tolerance: f64,
    pub cusum_slack: f64,
    pub cusum_limit: f64,
    /// Fraction of each new observation used in the moving average.
    pub ewma_alpha: f64,
    pub ewma_limit: f64,
    pub probation_weight: f64,
    /// Consecutive suspect rounds required before down-weighting.
    pub probation_rounds: usize,
    /// Additional consecutive suspect rounds before exclusion.
    pub quarantine_rounds: usize,
    /// Consecutive clean rounds with golden evidence required for recovery.
    pub recovery_rounds: usize,
}

impl Default for DriftConfig {
    fn default() -> Self {
        Self {
            window: 12,
            anchor_tolerance: 0.1,
            cusum_slack: 0.1,
            cusum_limit: 0.5,
            ewma_alpha: 0.5,
            ewma_limit: 0.18,
            probation_weight: 0.25,
            probation_rounds: 2,
            quarantine_rounds: 1,
            recovery_rounds: 3,
        }
    }
}

impl DriftConfig {
    pub fn validate(&self) -> Result<(), Error> {
        if self.window == 0
            || self.probation_rounds == 0
            || self.quarantine_rounds == 0
            || self.recovery_rounds == 0
            || !(0.0..=1.).contains(&self.anchor_tolerance)
            || !(0.0..1.).contains(&self.cusum_slack)
            || !self.cusum_limit.is_finite()
            || self.cusum_limit <= 0.
            || !(0. < self.ewma_alpha && self.ewma_alpha <= 1.)
            || !self.ewma_limit.is_finite()
            || self.ewma_limit <= self.cusum_slack
            || !(0. < self.probation_weight && self.probation_weight < 1.)
        {
            return Err(Error::InvalidConfig);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JudgeState {
    Active,
    Probation,
    Quarantined,
    Reinstated,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CalibrationMetrics {
    pub anchors: usize,
    /// Mean rating minus golden target. Positive indicates leniency.
    pub bias: Option<f64>,
    /// Judge standard deviation divided by target standard deviation.
    /// Undefined for constant targets.
    pub scale_ratio: Option<f64>,
    pub accuracy: Option<f64>,
    /// Mean squared deviation from golden targets (Brier score for binary targets).
    pub brier: Option<f64>,
    /// Mean fraction of comparable pairs reversed, weighting each observed round equally.
    pub inversion_rate: Option<f64>,
    pub kendall_tau: Option<f64>,
}

// Merge centered second moments so even single-anchor rounds contribute
// to rolling scale estimates. Storage is constant per round.
#[derive(Clone, Copy, Debug, Default)]
struct AnchorMoments {
    count: usize,
    correct: usize,
    squared_error: f64,
    mean: [f64; 2],
    m2: [f64; 2],
}

impl AnchorMoments {
    fn merge(&mut self, other: Self) {
        if other.count == 0 {
            return;
        }
        let total = self.count + other.count;
        let fraction = other.count as f64 / total as f64;
        for i in 0..2 {
            let delta = other.mean[i] - self.mean[i];
            self.mean[i] += fraction * delta;
            self.m2[i] += other.m2[i] + delta * delta * fraction * self.count as f64;
        }
        self.count = total;
        self.correct += other.correct;
        self.squared_error += other.squared_error;
    }

    fn metrics(self, inversion_rate: Option<f64>) -> CalibrationMetrics {
        let n = self.count as f64;
        CalibrationMetrics {
            anchors: self.count,
            bias: (self.count > 0).then(|| self.mean[0] - self.mean[1]),
            scale_ratio: (self.m2[1] > 0.).then(|| self.m2[0].sqrt() / self.m2[1].sqrt()),
            accuracy: (self.count > 0).then(|| self.correct as f64 / n),
            brier: (self.count > 0).then(|| self.squared_error / n),
            inversion_rate,
            kendall_tau: inversion_rate.map(|r| 1. - 2. * r),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DriftReading {
    pub observation: f64,
    /// Signed excursion on crossing a CUSUM limit. The sum then resets.
    pub cusum_alarm: Option<f64>,
    pub ewma: f64,
    pub ewma_alarm: bool,
}

#[derive(Debug, Clone, Copy)]
struct ControlChart {
    cusum: crate::meta_rating_scheduler::CusumDetector,
    ewma: f64,
}

impl ControlChart {
    fn new(config: DriftConfig) -> Result<Self, Error> {
        Ok(Self {
            cusum: crate::meta_rating_scheduler::CusumDetector::new(
                config.cusum_slack,
                config.cusum_limit,
            )
            .map_err(|_| Error::InvalidConfig)?,
            ewma: 0.,
        })
    }

    fn observe(&mut self, observation: f64, config: DriftConfig) -> Result<DriftReading, Error> {
        let alarm = self
            .cusum
            .update(observation)
            .map_err(|_| Error::NumericalLimit)?;
        self.ewma += config.ewma_alpha * (observation - self.ewma);
        Ok(DriftReading {
            observation,
            cusum_alarm: alarm.map(|a| match a.direction {
                crate::meta_rating_scheduler::Direction::Up => a.statistic,
                crate::meta_rating_scheduler::Direction::Down => -a.statistic,
            }),
            ewma: self.ewma,
            ewma_alarm: self.ewma.abs() >= config.ewma_limit,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub previous_state: JudgeState,
    /// State to apply to the next round.
    pub state: JudgeState,
    pub current: CalibrationMetrics,
    pub rolling: CalibrationMetrics,
    pub bias_chart: Option<DriftReading>,
    /// The greater of golden RMSE and the rank error used for control.
    /// For fully anchored pairs the engine checks the golden order here,
    /// preserving the raw leave-one-out rate in the calibration metrics.
    pub disagreement_chart: Option<DriftReading>,
    pub suspect_streak: usize,
    pub clean_streak: usize,
}

/// One monitor per stable judge identity. Quarantined judges keep receiving
/// calibration observations while contributing zero weight to consensus.
#[derive(Debug, Clone)]
pub struct JudgeMonitor {
    config: DriftConfig,
    state: JudgeState,
    history: std::collections::VecDeque<(AnchorMoments, Option<f64>)>,
    bias: ControlChart,
    disagreement: ControlChart,
    alarmed: bool,
    suspect: usize,
    clean: usize,
}

impl JudgeMonitor {
    pub fn new(config: DriftConfig) -> Result<Self, Error> {
        config.validate()?;
        let chart = ControlChart::new(config)?;
        Ok(Self {
            config,
            state: JudgeState::Active,
            history: Default::default(),
            bias: chart,
            disagreement: chart,
            alarmed: false,
            suspect: 0,
            clean: 0,
        })
    }

    pub fn state(&self) -> JudgeState {
        self.state
    }

    pub fn weight_factor(&self) -> f64 {
        match self.state {
            JudgeState::Active | JudgeState::Reinstated => 1.,
            JudgeState::Probation => self.config.probation_weight,
            JudgeState::Quarantined => 0.,
        }
    }

    fn rolling(&self) -> CalibrationMetrics {
        let mut pooled = AnchorMoments::default();
        let (mut sum, mut count) = (0., 0_usize);
        for &(batch, rate) in &self.history {
            pooled.merge(batch);
            if let Some(rate) = rate {
                sum += rate;
                count += 1;
            }
        }
        pooled.metrics((count > 0).then(|| sum / count as f64))
    }

    /// Observe (judge rating, golden target) pairs and the fraction of reversed
    /// comparable pairs against a ranking excluding this judge. Values are in
    /// [0, 1]. Missing evidence pauses the corresponding chart. A gap breaks
    /// consecutive streaks and cannot by itself restore voting rights.
    pub fn update(
        &mut self,
        anchors: &[(f64, f64)],
        inversion_rate: Option<f64>,
    ) -> Result<CalibrationReport, Error> {
        if inversion_rate.is_some_and(|p| !(0.0..=1.).contains(&p)) {
            return Err(Error::InvalidValue);
        }
        self.observe(anchors, inversion_rate, inversion_rate)
    }

    fn observe(
        &mut self,
        anchors: &[(f64, f64)],
        inversion_rate: Option<f64>,
        control_rate: Option<f64>,
    ) -> Result<CalibrationReport, Error> {
        let cfg = self.config;
        let mut batch = AnchorMoments::default();
        for &(rating, target) in anchors {
            if !(0.0..=1.).contains(&rating) || !(0.0..=1.).contains(&target) {
                return Err(Error::InvalidValue);
            }
            batch.merge(AnchorMoments {
                count: 1,
                correct: usize::from((rating - target).abs() <= cfg.anchor_tolerance),
                squared_error: (rating - target).powi(2),
                mean: [rating, target],
                m2: [0.; 2],
            });
        }
        let current = batch.metrics(inversion_rate);
        let disagreement = current
            .brier
            .map(f64::sqrt)
            .into_iter()
            .chain(control_rate)
            .reduce(f64::max);
        let bias_chart = current
            .bias
            .map(|x| self.bias.observe(x, cfg))
            .transpose()?;
        let disagreement_chart = disagreement
            .map(|x| self.disagreement.observe(x, cfg))
            .transpose()?;
        if self.history.len() == cfg.window {
            self.history.pop_front();
        }
        self.history.push_back((batch, inversion_rate));

        // Require an alarm and persistence. Latch a CUSUM crossing during
        // a continuing shift, but ignore stale chart tails on healthy rounds.
        let previous_state = self.state;
        if disagreement.is_some_and(|x| x > cfg.cusum_slack) {
            self.clean = 0;
            self.suspect = self.suspect.saturating_add(1);
            self.alarmed |= [bias_chart, disagreement_chart]
                .into_iter()
                .flatten()
                .any(|r| r.cusum_alarm.is_some() || r.ewma_alarm);
            if self.alarmed {
                self.state = match self.state {
                    JudgeState::Active | JudgeState::Reinstated
                        if self.suspect >= cfg.probation_rounds =>
                    {
                        self.suspect = 0;
                        JudgeState::Probation
                    }
                    JudgeState::Probation if self.suspect >= cfg.quarantine_rounds => {
                        JudgeState::Quarantined
                    }
                    state => state,
                };
            }
        } else {
            self.suspect = 0;
            self.alarmed = false;
            self.clean = if anchors.is_empty() {
                0
            } else {
                self.clean.saturating_add(1)
            };
            if self.clean >= cfg.recovery_rounds {
                self.state = match self.state {
                    JudgeState::Quarantined => JudgeState::Reinstated,
                    _ => JudgeState::Active,
                };
                if self.state != previous_state {
                    self.bias = ControlChart::new(cfg)?;
                    self.disagreement = self.bias;
                }
            }
        }
        Ok(CalibrationReport {
            previous_state,
            state: self.state,
            current,
            rolling: self.rolling(),
            bias_chart,
            disagreement_chart,
            suspect_streak: self.suspect,
            clean_streak: self.clean,
        })
    }
}

/// Scores are indexed by item, then criterion. Missing ratings are None.
/// Supply explicit rank groups to override the order of the score means,
/// for example when a judge supplies an independent pairwise assessment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scorecard {
    pub scores: Vec<Vec<Option<f64>>>,
    pub ranking: Option<Vec<Vec<usize>>>,
}

#[derive(Clone, Debug)]
pub struct AdjudicationConfig {
    pub metrics: Vec<Metric>,
    pub ties: TiePolicy,
    pub borda: BordaRule,
    pub bootstrap: BootstrapConfig,
    pub escalation: EscalationPolicy,
    pub drift: DriftConfig,
}

impl Default for AdjudicationConfig {
    fn default() -> Self {
        Self {
            metrics: vec![Metric::Interval],
            ties: TiePolicy::Half,
            borda: BordaRule::Standard,
            bootstrap: BootstrapConfig::default(),
            escalation: EscalationPolicy::default(),
            drift: DriftConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopPair {
    pub winner: usize,
    pub challenger: usize,
    pub coverage: usize,
    /// Change in Kemeny distance if just the top two swap.
    pub margin: f64,
    /// Largest possible reduction if a judge comparing both chooses
    /// the challenger. A strict reversal moves twice that judge's weight.
    pub flip_sensitivity: f64,
    pub unstable: bool,
}

fn top_pair(
    kemeny: &KemenyReport,
    m: &[Vec<f64>],
    ballots: &[Ballot],
    ranks: &[Vec<Option<usize>>],
) -> Result<Option<TopPair>, Error> {
    let &[winner, challenger, ..] = kemeny.ranking.as_slice() else {
        return Ok(None);
    };
    let margin = m[winner][challenger] - m[challenger][winner];
    let mut coverage = 0;
    let mut flip_sensitivity: f64 = 0.;
    for (ballot, rank) in ballots.iter().zip(ranks) {
        if ballot.weight > 0. {
            if let (Some(a), Some(b)) = (rank[winner], rank[challenger]) {
                coverage += 1;
                let change = if a < b {
                    2. * ballot.weight
                } else if a == b {
                    ballot.weight
                } else {
                    0.
                };
                flip_sensitivity = flip_sensitivity.max(finite(change)?);
            }
        }
    }
    Ok(Some(TopPair {
        winner,
        challenger,
        coverage,
        margin,
        flip_sensitivity,
        unstable: margin <= flip_sensitivity,
    }))
}

impl CriterionReport {
    // A close ranking warrants review but never overrides a harder
    // escalation or fabricates coverage where the panel was sparse.
    fn apply_stability(&mut self, top: &TopPair, min_ratings: usize) {
        let adjust = |decision: &mut Decision| {
            if top.coverage < min_ratings && *decision != Decision::HardEscalateArbitrator {
                *decision = Decision::InsufficientCoverage;
            } else if top.unstable && *decision == Decision::AcceptConsensus {
                *decision = Decision::SoftReview;
            }
        };
        adjust(&mut self.decision);
        adjust(&mut self.items[top.winner].decision);
        adjust(&mut self.items[top.challenger].decision);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdjudicationReport {
    pub round: u64,
    /// Judge order is fixed at engine construction. Zero denotes exclusion.
    pub effective_weights: Vec<f64>,
    pub pairwise: Matrix,
    pub borda: BordaReport,
    pub kemeny: KemenyReport,
    pub top_pair: Option<TopPair>,
    pub criteria: Vec<CriterionReport>,
    /// Interval alpha of the judges' per-item means over observed criteria.
    /// The decision also reflects the top-two sensitivity check.
    pub composite: CriterionReport,
    pub calibration: Vec<CalibrationReport>,
}

fn consensus(m: &[Vec<f64>]) -> Result<KemenyReport, Error> {
    match kemeny_exact(m) {
        Err(Error::TooLarge) => kemeny_heuristic(m),
        result => result,
    }
}

// A high-weight outlier can dominate everyone else's leave-one-out panel.
// Retain the raw peer metric, but use known strict golden orders in the
// control chart where available. Neither metric treats ID ties as evidence.
fn inversion_rates(
    rank: &[Option<usize>],
    peers: &[Vec<f64>],
    consensus: &[usize],
    targets: &[Option<f64>],
) -> (Option<f64>, Option<f64>) {
    let (mut reversed, mut pairs) = (0usize, 0usize);
    let (mut errors, mut comparisons) = (0usize, 0usize);
    for (i, &a) in consensus.iter().enumerate() {
        for &b in &consensus[i + 1..] {
            let (Some(x), Some(y)) = (rank[a], rank[b]) else {
                continue;
            };
            if x == y {
                continue;
            }
            let peer_error = (peers[a][b] != peers[b][a]).then_some(x > y);
            if let Some(error) = peer_error {
                pairs += 1;
                reversed += usize::from(error);
            }
            let control_error = match (targets[a], targets[b]) {
                (Some(u), Some(v)) if u != v => Some((x < y) != (u > v)),
                _ => peer_error,
            };
            if let Some(error) = control_error {
                comparisons += 1;
                errors += usize::from(error);
            }
        }
    }
    (
        (pairs > 0).then(|| reversed as f64 / pairs as f64),
        (comparisons > 0).then(|| errors as f64 / comparisons as f64),
    )
}

/// A fixed panel of judges, indexed in the order of their base weights.
/// A judge with missing data retains its slot and submits an empty scorecard
/// (all ratings None). Item identities need only be consistent within a round.
///
/// ```
/// use upp_core::rubric_adjudication_consensus::*;
///
/// let mut engine = AdjudicationEngine::new(&[1., 1., 1.], Default::default())?;
/// let card = Scorecard { scores: vec![vec![Some(0.)], vec![Some(1.)]], ranking: None };
/// let report = engine.adjudicate(&vec![card; 3], &[])?;
/// assert_eq!(report.kemeny.ranking, [1, 0]);
/// assert_eq!(report.composite.decision, Decision::AcceptConsensus);
/// # Ok::<(), Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct AdjudicationEngine {
    config: AdjudicationConfig,
    weights: Vec<f64>,
    monitors: Vec<JudgeMonitor>,
    round: u64,
}

impl AdjudicationEngine {
    pub fn new(weights: &[f64], config: AdjudicationConfig) -> Result<Self, Error> {
        if weights.is_empty() || config.metrics.is_empty() {
            return Err(Error::InvalidSize);
        }
        if !weights.iter().copied().all(valid_weight) {
            return Err(Error::InvalidValue);
        }
        config.bootstrap.validate()?;
        config.escalation.validate()?;
        let monitors = vec![JudgeMonitor::new(config.drift)?; weights.len()];
        Ok(Self {
            config,
            weights: weights.to_vec(),
            monitors,
            round: 0,
        })
    }

    /// Run one atomic round. Golden targets use the scorecard shape, with
    /// None for unanchored cells. An empty slice disables golden scoring.
    /// Active judges each contribute one observation to alpha, irrespective
    /// of rank weight. Quarantined judges are evaluated only in shadow.
    /// When both candidates have complete, distinct golden means, these
    /// take precedence over peer order for drift alarms.
    /// Oversized SCCs use [`kemeny_heuristic`], including in peer rankings.
    pub fn adjudicate(
        &mut self,
        cards: &[Scorecard],
        golden: &[Vec<Option<f64>>],
    ) -> Result<AdjudicationReport, Error> {
        let cfg = &self.config;
        let n = cards.first().ok_or(Error::InvalidSize)?.scores.len();
        if cards.len() != self.weights.len() || n == 0 {
            return Err(Error::InvalidSize);
        }
        for scores in cards
            .iter()
            .map(|card| card.scores.as_slice())
            .chain((!golden.is_empty()).then_some(golden))
        {
            if scores.len() != n || scores.iter().any(|row| row.len() != cfg.metrics.len()) {
                return Err(Error::InvalidSize);
            }
            if scores
                .iter()
                .flatten()
                .flatten()
                .any(|x| !(0.0..=1.).contains(x))
            {
                return Err(Error::InvalidValue);
            }
        }

        let round = self.round.checked_add(1).ok_or(Error::NumericalLimit)?;
        let effective_weights: Vec<_> = self
            .weights
            .iter()
            .zip(&self.monitors)
            .map(|(w, monitor)| w * monitor.weight_factor())
            .collect();
        let mut composite_units = vec![vec![None; cards.len()]; n];
        let mut ballots = Vec::with_capacity(cards.len());
        for (j, card) in cards.iter().enumerate() {
            let weight = effective_weights[j];
            let mut means = Vec::with_capacity(n);
            for (row, unit) in card.scores.iter().zip(&mut composite_units) {
                let count = row.iter().flatten().count();
                let mean = (count > 0).then(|| row.iter().flatten().sum::<f64>() / count as f64);
                means.push(mean);
                if weight > 0. {
                    unit[j] = mean;
                }
            }
            ballots.push(match &card.ranking {
                Some(groups) => Ballot {
                    weight,
                    groups: groups.clone(),
                },
                None => Ballot::from_scores(&means, weight)?,
            });
        }
        let borda = weighted_borda(n, &ballots, cfg.borda)?;
        let ranks: Vec<_> = ballots.iter().map(|b| b.positions(n)).collect();
        let pairwise = tally(&ballots, &ranks, cfg.ties, None)?;
        let kemeny = consensus(&pairwise)?;
        let top_pair = top_pair(&kemeny, &pairwise, &ballots, &ranks)?;
        let mut composite = assess_criterion(
            &composite_units,
            Metric::Interval,
            cfg.bootstrap,
            cfg.escalation,
        )?;
        if let Some(top) = &top_pair {
            composite.apply_stability(top, cfg.escalation.min_ratings);
        }
        let mut criteria = Vec::with_capacity(cfg.metrics.len());
        for (c, &metric) in cfg.metrics.iter().enumerate() {
            let units: Vec<Vec<_>> = (0..n)
                .map(|i| {
                    cards
                        .iter()
                        .zip(&effective_weights)
                        .map(|(card, &w)| if w > 0. { card.scores[i][c] } else { None })
                        .collect()
                })
                .collect();
            criteria.push(assess_criterion(
                &units,
                metric,
                cfg.bootstrap,
                cfg.escalation,
            )?);
        }

        let mut monitors = self.monitors.clone();
        let mut calibration = Vec::with_capacity(cards.len());
        let mut targets = vec![None; n];
        for (target, row) in targets.iter_mut().zip(golden) {
            *target = row
                .iter()
                .copied()
                .sum::<Option<f64>>()
                .map(|sum| sum / row.len() as f64);
        }
        for (j, monitor) in monitors.iter_mut().enumerate() {
            let anchors: Vec<_> = cards[j]
                .scores
                .iter()
                .flatten()
                .zip(golden.iter().flatten())
                .filter_map(|(&rating, &target)| rating.zip(target))
                .collect();
            let (inversions, control) = if ballots[j].groups.len() < 2 {
                (None, None)
            } else if effective_weights[j] == 0. {
                inversion_rates(&ranks[j], &pairwise, &kemeny.ranking, &targets)
            } else {
                let peers = tally(&ballots, &ranks, cfg.ties, Some(j))?;
                let peer_order = consensus(&peers)?;
                inversion_rates(&ranks[j], &peers, &peer_order.ranking, &targets)
            };
            calibration.push(monitor.observe(&anchors, inversions, control)?);
        }
        self.monitors = monitors;
        self.round = round;
        Ok(AdjudicationReport {
            round,
            effective_weights,
            pairwise,
            borda,
            kemeny,
            top_pair,
            criteria,
            composite,
            calibration,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-12, "expected {b}, got {a}");
    }
    fn strict_vote(order: &[usize], weight: f64) -> Ballot {
        Ballot {
            weight,
            groups: order.iter().map(|&id| vec![id]).collect(),
        }
    }

    #[test]
    fn scorecard_omits_missing_and_preserves_exact_ties() {
        let ballot =
            Ballot::from_scores(&[None, Some(0.5), Some(1.), Some(0.5), Some(0.)], 2.5).unwrap();
        assert_eq!(ballot.groups, [vec![2], vec![1, 3], vec![4]]);
        close(ballot.weight, 2.5);
        assert!(Ballot::from_scores(&[Some(f64::NAN)], 1.).is_err());
    }

    #[test]
    fn tied_votes_split_mass_but_abstentions_add_no_edges() {
        let ballots = [
            Ballot {
                weight: 3.,
                groups: vec![vec![0, 2], vec![1]],
            },
            strict_vote(&[1, 0], 0.5),
            strict_vote(&[3, 0, 1, 2], 0.),
        ];
        let half = pairwise_matrix(4, &ballots, TiePolicy::Half).unwrap();
        assert_eq!(
            half,
            [
                vec![0., 3., 1.5, 0.],
                vec![0.5, 0., 0., 0.],
                vec![1.5, 3., 0., 0.],
                vec![0.; 4],
            ]
        );
        let mut expected = half;
        expected[0][2] = 0.;
        expected[2][0] = 0.;
        assert_eq!(
            pairwise_matrix(4, &ballots, TiePolicy::Ignore).unwrap(),
            expected
        );
    }

    #[test]
    fn half_ties_add_only_a_constant_to_kemeny_distance() {
        let ballots = [
            Ballot {
                groups: vec![vec![2, 0, 1]],
                weight: 0.5,
            },
            strict_vote(&[1, 0, 2], 1.),
        ];
        let solve = |policy| kemeny_exact(&pairwise_matrix(3, &ballots, policy).unwrap()).unwrap();
        let strict = solve(TiePolicy::Ignore);
        let half = solve(TiePolicy::Half);
        assert_eq!(strict.ranking, half.ranking);
        assert_eq!(strict.margin, half.margin);
        close(half.distance - strict.distance, 0.75);
    }

    #[test]
    fn aggregation_rejects_malformed_tiers_and_bad_weights() {
        for ballot in [
            strict_vote(&[1, 0, 1], 1.),
            strict_vote(&[0, 3], 1.),
            Ballot {
                weight: 1.,
                groups: vec![vec![1, 1]],
            },
            Ballot {
                weight: 1.,
                groups: vec![vec![0], vec![]],
            },
            strict_vote(&[0], -0.5),
            strict_vote(&[0], f64::NAN),
            strict_vote(&[0], f64::INFINITY),
        ] {
            let ballots = [ballot];
            assert!(pairwise_matrix(3, &ballots, TiePolicy::Half).is_err());
            assert!(weighted_borda(3, &ballots, BordaRule::Standard).is_err());
        }
    }

    #[test]
    fn borda_shares_occupied_slots_and_orders_ties_by_id() {
        let ballots = [Ballot {
            groups: vec![vec![2, 0], vec![1], vec![3]],
            weight: 2.,
        }];
        let standard = weighted_borda(4, &ballots, BordaRule::Standard).unwrap();
        assert_eq!(standard.scores, [5., 2., 5., 0.]);
        assert_eq!(standard.ranking, [0, 2, 1, 3]);
        assert_eq!(standard.groups, [vec![0, 2], vec![1], vec![3]]);
        let harmonic = weighted_borda(4, &ballots, BordaRule::Dowdall).unwrap();
        assert_eq!(harmonic.scores, [1.5, 2. / 3., 1.5, 0.5]);
    }

    #[test]
    fn partial_borda_uses_only_listed_positions() {
        let ballots = [strict_vote(&[3, 1, 4], 0.5)];
        let standard = weighted_borda(5, &ballots, BordaRule::Standard).unwrap();
        assert_eq!(standard.scores, [0., 0.5, 0., 1., 0.]);
        assert_eq!(standard.groups.last().unwrap(), &[0, 2, 4]);
        let harmonic = weighted_borda(5, &ballots, BordaRule::Dowdall).unwrap();
        assert_eq!(harmonic.scores, [0., 0.25, 0., 0.5, 1. / 6.]);
    }

    #[test]
    fn dowdall_prefers_first_places_over_consistent_seconds() {
        let ballots = [
            strict_vote(&[0, 1, 2, 3], 3.),
            strict_vote(&[2, 1, 3, 0], 2.),
        ];
        let standard = weighted_borda(4, &ballots, BordaRule::Standard).unwrap();
        let harmonic = weighted_borda(4, &ballots, BordaRule::Dowdall).unwrap();
        assert_eq!(standard.scores, [9., 10., 9., 2.]);
        assert_eq!(standard.ranking[0], 1);
        assert_eq!(harmonic.ranking[0], 0);
        close(harmonic.scores[0], 3.5);
    }

    #[test]
    fn raising_a_candidate_increases_its_borda_lead() {
        for rule in [BordaRule::Standard, BordaRule::Dowdall] {
            let count = |order: &[usize]| {
                weighted_borda(
                    3,
                    &[strict_vote(&[2, 1, 0], 4.), strict_vote(order, 1.)],
                    rule,
                )
                .unwrap()
            };
            let before = count(&[0, 1, 2]);
            let after = count(&[2, 0, 1]);
            assert_eq!(before.ranking[0], 2);
            assert_eq!(after.ranking[0], 2);
            for id in [0, 1] {
                assert!(after.scores[2] - after.scores[id] > before.scores[2] - before.scores[id]);
            }
        }
    }

    #[test]
    fn borda_scores_are_neutral_under_candidate_renaming() {
        let rename = [3, 1, 0, 2];
        let ballots = [strict_vote(&[1, 2, 3], 2.), strict_vote(&[3, 2, 0, 1], 1.)];
        let permuted = [strict_vote(&[1, 0, 2], 2.), strict_vote(&[2, 0, 3, 1], 1.)];
        for rule in [BordaRule::Standard, BordaRule::Dowdall] {
            let a = weighted_borda(4, &ballots, rule).unwrap();
            let b = weighted_borda(4, &permuted, rule).unwrap();
            for (i, &id) in rename.iter().enumerate() {
                close(a.scores[i], b.scores[id]);
            }
        }
    }

    #[test]
    fn trusted_judge_outweighs_opposing_majority() {
        let ballots = [
            strict_vote(&[1, 2, 0], 3.),
            strict_vote(&[0, 2, 1], 1.),
            strict_vote(&[0, 2, 1], 1.),
        ];
        let borda = weighted_borda(3, &ballots, BordaRule::Standard).unwrap();
        let matrix = pairwise_matrix(3, &ballots, TiePolicy::Half).unwrap();
        let exact = kemeny_exact(&matrix).unwrap();
        assert_eq!(borda.ranking, [1, 2, 0]);
        assert_eq!(exact.ranking, borda.ranking);
        close(exact.distance, 6.);
        close(kemeny_distance(&matrix, &[0, 2, 1]).unwrap(), 9.);
    }

    // Independent n! oracle. Traverse in dictionary order and retain the best two
    // costs, including equal scores from distinct permutations.
    fn check_against_permutations(matrix: &[Vec<f64>]) {
        let mut order: Vec<_> = (0..matrix.len()).collect();
        let mut winner = order.clone();
        let (mut best, mut second, mut count) = (f64::INFINITY, f64::INFINITY, 0_u64);
        loop {
            let mut cost = 0.;
            for (i, &a) in order.iter().enumerate() {
                for &b in &order[..i] {
                    cost += matrix[a][b];
                }
            }
            if cost < best {
                second = best;
                best = cost;
                count = 1;
                winner.clone_from(&order);
            } else {
                second = second.min(cost);
                count += u64::from(cost == best);
            }
            let Some(i) = order.windows(2).rposition(|w| w[0] < w[1]) else {
                break;
            };
            let j = order.iter().rposition(|&x| x > order[i]).unwrap();
            order.swap(i, j);
            order[i + 1..].reverse();
        }
        let report = kemeny_exact(matrix).unwrap();
        assert!(report.exact);
        assert_eq!(report.ranking, winner, "{matrix:?}");
        assert_eq!(report.optimal_count, Some(count), "{matrix:?}");
        close(report.distance, best);
        close(report.margin.unwrap(), second - best);
        close(report.gap_upper_bound, 0.);
    }

    fn random_elections(weighted_sparse: bool) {
        let mut state = 0x37b2_32a4_582c_9157_u64;
        let mut draw = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize % bound
        };
        for n in 3..=7 {
            for sample in 0..12 {
                let mut ballots = Vec::new();
                for _ in 0..(5 + sample % 4) {
                    let mut ids: Vec<_> = (0..n).collect();
                    for i in (1..n).rev() {
                        ids.swap(i, draw(i + 1));
                    }
                    if weighted_sparse {
                        let mut scores = vec![None; n];
                        for &id in &ids[..2 + draw(n - 1)] {
                            scores[id] = Some(draw(3) as f64 / 2.);
                        }
                        ballots
                            .push(Ballot::from_scores(&scores, (1 + draw(7)) as f64 / 4.).unwrap());
                    } else {
                        ballots.push(strict_vote(&ids, 1.));
                    }
                }
                let ties = if sample % 2 == 0 {
                    TiePolicy::Half
                } else {
                    TiePolicy::Ignore
                };
                check_against_permutations(&pairwise_matrix(n, &ballots, ties).unwrap());
            }
        }
    }

    #[test]
    fn kemeny_matches_exhaustive_random_unit_ballots_three_through_seven() {
        random_elections(false);
    }

    #[test]
    fn kemeny_matches_exhaustive_weighted_sparse_tied_ballots_three_through_seven() {
        random_elections(true);
    }

    #[test]
    fn rotational_condorcet_cycles_match_exhaustive_search() {
        for n in 3..=7 {
            let ballots: Vec<_> = (0..n)
                .map(|start| {
                    let order: Vec<_> = (start..n).chain(0..start).collect();
                    strict_vote(&order, 1.)
                })
                .collect();
            let matrix = pairwise_matrix(n, &ballots, TiePolicy::Ignore).unwrap();
            check_against_permutations(&matrix);
            let report = kemeny_exact(&matrix).unwrap();
            assert_eq!(report.proof.component_sizes, [n]);
            assert!(report.optimal_count.unwrap() >= n as u64);
        }
    }

    #[test]
    fn overlapping_triangles_cannot_charge_the_shared_edge_twice() {
        // Reversing 0 -> 1 resolves both cycles at a cost of five.
        let m = vec![
            vec![0., 5., 0., 0.],
            vec![0., 0., 8., 8.],
            vec![3., 0., 0., 4.],
            vec![3., 0., 0., 0.],
        ];
        check_against_permutations(&m);
        let report = kemeny_exact(&m).unwrap();
        assert_eq!(report.ranking, [1, 2, 3, 0]);
        close(report.distance, 5.);
        close(report.margin.unwrap(), 1.);
    }

    #[test]
    fn condorcet_winner_and_loser_bracket_a_cycle() {
        let ballots = [
            strict_vote(&[4, 1, 2, 3, 0], 1.),
            strict_vote(&[4, 2, 3, 1, 0], 1.),
            strict_vote(&[4, 3, 1, 2, 0], 1.),
        ];
        let m = pairwise_matrix(5, &ballots, TiePolicy::Half).unwrap();
        let report = kemeny_exact(&m).unwrap();
        assert_eq!(report.proof.component_sizes, [1, 3, 1]);
        assert_eq!(report.ranking, [4, 1, 2, 3, 0]);
        assert_eq!(report.optimal_count, Some(3));
        close(report.distance, 4.);
    }

    #[test]
    fn smith_set_precedes_every_outsider_even_with_low_support() {
        let ballots = [
            strict_vote(&[2, 4, 3, 0, 1], 1.),
            strict_vote(&[4, 3, 2, 1, 0], 1.),
            strict_vote(&[3, 2, 4, 0, 1], 1.),
            strict_vote(&[1, 0], 100.),
        ];
        let m = pairwise_matrix(5, &ballots, TiePolicy::Ignore).unwrap();
        let report = kemeny_exact(&m).unwrap();
        assert_eq!(report.proof.component_sizes, [3, 1, 1]);
        assert_eq!(report.ranking, [2, 4, 3, 1, 0]);
        check_against_permutations(&m);
    }

    fn cycle_blocks(blocks: usize) -> Matrix {
        let n = 3 * blocks;
        let mut m = vec![vec![0.; n]; n];
        for (a, row) in m.iter_mut().enumerate() {
            for (b, votes) in row.iter_mut().enumerate() {
                if a / 3 < b / 3 {
                    *votes = 3.;
                } else if a / 3 == b / 3 && a != b {
                    *votes = if (a + 1) % 3 == b % 3 { 2. } else { 1. };
                }
            }
        }
        m
    }

    #[test]
    fn decomposed_search_visits_fewer_nodes_than_monolithic_search() {
        let mut m = cycle_blocks(4);
        for (i, row) in m.iter_mut().enumerate() {
            row[(i / 3 + 1) * 3..].fill(0.125);
            if i % 3 == 2 {
                row[i - 2] = 1.5;
            }
        }
        let split = kemeny_exact(&m).unwrap();
        let whole = solve_exact(&m, false).unwrap();
        assert_eq!(split.proof.component_sizes, [3; 4]);
        assert!(split.proof.nodes_explored < whole.proof.nodes_explored);
        assert_eq!(split.ranking, whole.ranking);
        assert_eq!(split.optimal_count, Some(1));
        assert_eq!(split.optimal_count, whole.optimal_count);
        assert_eq!(split.margin, whole.margin);
        close(split.distance, whole.distance);
    }

    #[test]
    fn cheapest_runner_up_can_cross_a_component_boundary() {
        let m = vec![
            vec![0., 7., 0., 8.],
            vec![0., 0., 6., 8.],
            vec![1., 0., 0., 0.25],
            vec![0.; 4],
        ];
        let report = kemeny_exact(&m).unwrap();
        assert_eq!(report.proof.component_sizes, [3, 1]);
        assert_eq!(report.ranking, [0, 1, 2, 3]);
        close(report.margin.unwrap(), 0.25);
        check_against_permutations(&m);
    }

    #[test]
    fn incomparable_chains_count_every_optimal_interleaving() {
        let m = pairwise_matrix(
            4,
            &[strict_vote(&[2, 0], 1.), strict_vote(&[3, 1], 1.)],
            TiePolicy::Half,
        )
        .unwrap();
        let report = kemeny_exact(&m).unwrap();
        assert_eq!(report.ranking, [2, 0, 3, 1]);
        assert_eq!(report.optimal_count, Some(6));
        assert_eq!(report.margin, Some(0.));
        check_against_permutations(&m);
    }

    #[test]
    fn all_tied_election_has_factorial_multiplicity() {
        let report = kemeny_exact(&vec![vec![0.; 14]; 14]).unwrap();
        assert_eq!(report.ranking, (0..14).collect::<Vec<_>>());
        assert_eq!(report.optimal_count, Some(87_178_291_200));
        assert_eq!(report.margin, Some(0.));
        close(report.distance, 0.);
    }

    #[test]
    fn exact_limit_applies_per_component() {
        let report = kemeny_exact(&cycle_blocks(8)).unwrap();
        assert_eq!(report.proof.component_sizes, [3; 8]);
        assert_eq!(report.ranking, (0..24).collect::<Vec<_>>());
        assert_eq!(report.optimal_count, Some(6561));
        close(report.distance, 32.);
    }

    // All edges agree with ascending order except a single, cheaper back edge.
    fn nearly_transitive_cycle(n: usize) -> Matrix {
        let mut m = vec![vec![0.; n]; n];
        for (a, row) in m.iter_mut().enumerate() {
            row[a + 1..].fill(5.);
        }
        m[0][n - 1] = 0.;
        m[n - 1][0] = 2.;
        m
    }

    #[test]
    fn branch_and_bound_prunes_large_strongly_connected_elections() {
        for n in 10..=14 {
            let report = kemeny_exact(&nearly_transitive_cycle(n)).unwrap();
            assert_eq!(report.proof.component_sizes, [n]);
            assert!(report.proof.pruned > 0);
            assert!(report.proof.nodes_explored < 1_000_000);
            assert_eq!(report.ranking, (0..n).collect::<Vec<_>>());
            assert_eq!(report.optimal_count, Some(1));
            close(report.distance, 2.);
            close(report.margin.unwrap(), 5.);
        }
    }

    #[test]
    fn heuristic_gap_certificate_bounds_true_suboptimality() {
        let m = cycle_blocks(3);
        let approx = kemeny_heuristic(&m).unwrap();
        let exact = kemeny_exact(&m).unwrap();
        close(approx.lower_bound, 9.);
        close(approx.gap_upper_bound, approx.distance - approx.lower_bound);
        assert!(approx.distance >= exact.distance);
        assert!(approx.distance - exact.distance <= approx.gap_upper_bound);
        close(
            kemeny_distance(&m, &approx.ranking).unwrap(),
            approx.distance,
        );
    }

    #[test]
    fn oversized_cycle_uses_reproducible_local_search() {
        let m = nearly_transitive_cycle(40);
        assert!(kemeny_exact(&m).is_err());
        let first = kemeny_heuristic(&m).unwrap();
        let again = kemeny_heuristic(&m).unwrap();
        assert!(!first.exact);
        assert_eq!(first.ranking, again.ranking);
        close(first.distance, 2.);
        close(first.gap_upper_bound, 2.);
    }

    #[test]
    fn impossible_tournaments_and_invalid_permutations_are_rejected() {
        for m in [
            vec![],
            vec![vec![0., 1.], vec![1.]],
            vec![vec![0., -1.], vec![2., 0.]],
            vec![vec![0., f64::NAN], vec![0., 0.]],
            vec![vec![0., 1.], vec![f64::INFINITY, 0.]],
        ] {
            assert!(kemeny_exact(&m).is_err());
            assert!(kemeny_heuristic(&m).is_err());
        }
        let m = cycle_blocks(1);
        for order in [vec![0, 1], vec![0, 1, 1], vec![0, 1, 3]] {
            assert!(kemeny_distance(&m, &order).is_err());
        }
    }

    #[test]
    fn singleton_has_one_optimum_and_no_runner_up() {
        let report = kemeny_exact(&[vec![0.]]).unwrap();
        assert_eq!(report.ranking, [0]);
        assert_eq!(report.optimal_count, Some(1));
        assert_eq!(report.margin, None);
        close(report.distance, 0.);
    }

    #[test]
    fn a_representable_one_ulp_margin_is_not_a_tie() {
        let m = vec![vec![0., 1.], vec![1. + f64::EPSILON, 0.]];
        let report = kemeny_exact(&m).unwrap();
        assert_eq!(report.ranking, [1, 0]);
        assert_eq!(report.optimal_count, Some(1));
        assert_eq!(report.margin, Some(f64::EPSILON));
    }

    #[test]
    fn multiplicity_overflow_does_not_invalidate_an_exact_ranking() {
        // Each of the 41 blocks has three optimal rotations and 3^41 exceeds u64.
        let report = kemeny_exact(&cycle_blocks(41)).unwrap();
        assert!(report.exact);
        assert_eq!(report.optimal_count, None);
        assert_eq!(report.margin, Some(0.));
        close(report.distance, 164.);
    }
    // Krippendorff, Computing Krippendorff’s Alpha-Reliability (2011),
    // sections C–D, pp. 4–8. The fractions below are from the published
    // coincidence table (margins 9, 13, 10, 5, 3) before rounding.
    // https://www.asc.upenn.edu/sites/default/files/2021-03/Computing%20Krippendorff%27s%20Alpha-Reliability.pdf
    fn textbook_units() -> Vec<Vec<Option<f64>>> {
        [
            [1, 1, 0, 1],
            [2, 2, 3, 2],
            [3, 3, 3, 3],
            [3, 3, 3, 3],
            [2, 2, 2, 2],
            [1, 2, 3, 4],
            [4, 4, 4, 4],
            [1, 1, 2, 1],
            [2, 2, 2, 2],
            [0, 5, 5, 5],
            [0, 0, 1, 1],
            [0, 3, 0, 0],
        ]
        .into_iter()
        .map(|row| row.map(|x| (x != 0).then_some(f64::from(x))).to_vec())
        .collect()
    }

    fn no_resampling() -> BootstrapConfig {
        BootstrapConfig {
            samples: 0,
            ..Default::default()
        }
    }

    fn textbook_check(metric: Metric, observed: f64, expected: f64, alpha: f64) {
        let report = krippendorff_alpha(&textbook_units(), metric, no_resampling()).unwrap();
        assert_eq!((report.pairable_units, report.pairable_ratings), (11, 40));
        close(report.observed_disagreement.unwrap(), observed);
        close(report.expected_disagreement.unwrap(), expected);
        close(report.alpha.unwrap(), alpha);
        assert_eq!((report.alpha_ci_low, report.alpha_ci_high), (None, None));
    }

    #[test]
    fn nominal_alpha_textbook() {
        textbook_check(Metric::Nominal, 1. / 5., 152. / 195., 113. / 152.);
    }

    #[test]
    fn ordinal_alpha_textbook() {
        textbook_check(Metric::Ordinal, 1891. / 40., 3329. / 13., 108577. / 133160.);
    }

    #[test]
    fn interval_alpha_textbook() {
        textbook_check(Metric::Interval, 13. / 30., 112. / 39., 951. / 1120.);
    }

    #[test]
    fn ratio_alpha_textbook() {
        textbook_check(
            Metric::Ratio,
            59357. / 2646000.,
            4570493. / 41277600.,
            18222619. / 22852465.,
        );
    }

    fn rated_pairs(rows: &[[f64; 2]]) -> Vec<Vec<Option<f64>>> {
        rows.iter().map(|row| row.map(Some).to_vec()).collect()
    }

    #[test]
    fn perfect_alpha_for_every_scale_including_ratio_zero() {
        let units = rated_pairs(&[[-0., 0.], [1., 1.], [2., 2.]]);
        for metric in [
            Metric::Nominal,
            Metric::Ordinal,
            Metric::Interval,
            Metric::Ratio,
        ] {
            let r = krippendorff_alpha(&units, metric, no_resampling()).unwrap();
            assert_eq!(r.observed_disagreement, Some(0.));
            assert_eq!(r.alpha, Some(1.));
        }
    }

    #[test]
    fn singleton_and_empty_units_contribute_no_coincidences() {
        let units = [vec![None, None], vec![None, Some(9.)], vec![Some(1.), None]];
        let report = krippendorff_alpha(&units, Metric::Interval, Default::default()).unwrap();
        assert_eq!(report, AlphaReport::default());
    }

    #[test]
    fn no_variation_has_undefined_alpha() {
        let units = rated_pairs(&[[0., 0.]; 4]);
        let report = krippendorff_alpha(&units, Metric::Ratio, Default::default()).unwrap();
        assert_eq!(report.expected_disagreement, Some(0.));
        assert_eq!(report.alpha, None);
        assert_eq!(report.valid_samples, 0);
    }

    #[test]
    fn systematic_inversion_is_worse_than_chance() {
        let units = rated_pairs(&[[0., 1.], [1., 0.], [0., 1.], [1., 0.]]);
        let report = krippendorff_alpha(&units, Metric::Interval, no_resampling()).unwrap();
        close(report.alpha.unwrap(), -0.75);
    }

    #[test]
    fn uniform_independent_labels_approach_chance() {
        let units = rated_pairs(&[[0., 0.], [0., 1.], [1., 0.], [1., 1.]].repeat(100));
        let report = krippendorff_alpha(&units, Metric::Nominal, no_resampling()).unwrap();
        // Sampling without replacement contributes the finite-panel correction.
        close(report.alpha.unwrap(), 1. / 800.);
    }

    #[test]
    fn ordinal_alpha_ignores_monotone_relabeling_and_lone_outlier() {
        let mut units = textbook_units();
        for x in units.iter_mut().flatten().flatten() {
            *x = x.powi(3);
        }
        units[11][1] = Some(-100.);
        let report = krippendorff_alpha(&units, Metric::Ordinal, no_resampling()).unwrap();
        close(report.alpha.unwrap(), 108577. / 133160.);
    }

    #[test]
    fn interval_alpha_is_translation_and_scale_invariant() {
        let mut units = textbook_units();
        for x in units.iter_mut().flatten().flatten() {
            *x = 1e16 - 2. * *x;
        }
        let report = krippendorff_alpha(&units, Metric::Interval, no_resampling()).unwrap();
        close(report.alpha.unwrap(), 951. / 1120.);
    }

    #[test]
    fn ratio_scale_handles_large_values_without_overflow() {
        let units = rated_pairs(&[[0., 1.], [1., 2.], [2., 2.]]);
        let large = rated_pairs(&[[0., 8e307], [8e307, 1.6e308], [1.6e308, 1.6e308]]);
        let alpha = |rows: &[Vec<_>]| {
            krippendorff_alpha(rows, Metric::Ratio, no_resampling())
                .unwrap()
                .alpha
                .unwrap()
        };
        close(alpha(&units), alpha(&large));
    }

    #[test]
    fn alpha_rejects_empty_and_ragged_inputs() {
        for units in [vec![], vec![vec![]], vec![vec![None], vec![None, None]]] {
            assert_eq!(
                krippendorff_alpha(&units, Metric::Interval, no_resampling()),
                Err(Error::InvalidSize)
            );
        }
    }

    #[test]
    fn invalid_singleton_and_negative_ratio_are_rejected() {
        for x in [-1., f64::INFINITY, f64::NAN] {
            let units = [vec![Some(1.), Some(2.)], vec![Some(x), None]];
            assert_eq!(
                krippendorff_alpha(&units, Metric::Ratio, no_resampling()),
                Err(Error::InvalidValue)
            );
        }
    }

    #[test]
    fn interval_range_errors_do_not_serialize_as_agreement() {
        for x in [f64::MAX, f64::MIN_POSITIVE] {
            let units = rated_pairs(&[[-x, x], [x, x]]);
            assert_eq!(
                krippendorff_alpha(&units, Metric::Interval, no_resampling()),
                Err(Error::NumericalLimit)
            );
        }
    }

    #[test]
    fn bootstrap_resamples_whole_units_and_recomputes_ordinal_margins() {
        let cfg = BootstrapConfig {
            samples: 101,
            seed: 42,
            confidence: 0.9,
        };
        let run = || krippendorff_alpha(&textbook_units(), Metric::Ordinal, cfg).unwrap();
        let report = run();
        assert_eq!(report, run());
        assert_eq!(report.valid_samples, 101);
        // Exact 6th and 96th order statistics using direct pair enumeration.
        close(report.alpha_ci_low.unwrap(), 76411. / 141491.);
        close(report.alpha_ci_high.unwrap(), 2071. / 2091.);
    }

    #[test]
    fn bootstrap_excludes_zero_variation_draws() {
        let units = rated_pairs(&[[0., 0.], [1., 1.]]);
        let cfg = BootstrapConfig::default();
        let report = krippendorff_alpha(&units, Metric::Nominal, cfg).unwrap();
        assert!((2..cfg.samples).contains(&report.valid_samples));
        assert_eq!(
            (report.alpha_ci_low, report.alpha_ci_high),
            (Some(1.), Some(1.))
        );
    }

    #[test]
    fn bootstrap_requires_valid_coverage_and_sample_size() {
        let mut cfg = BootstrapConfig {
            samples: 1,
            ..Default::default()
        };
        assert_eq!(cfg.validate(), Err(Error::InvalidConfig));
        cfg.samples = 10;
        for confidence in [0., 1., f64::NAN] {
            cfg.confidence = confidence;
            assert_eq!(cfg.validate(), Err(Error::InvalidConfig));
        }
    }

    #[test]
    fn alpha_policy_accepts_inclusive_thresholds() {
        let policy = EscalationPolicy::default();
        assert_eq!(policy.classify(Some(0.8), 2), Decision::AcceptConsensus);
        assert_eq!(policy.classify(Some(0.667), 2), Decision::SoftReview);
        assert_eq!(
            policy.classify(Some(0.666), 2),
            Decision::HardEscalateArbitrator
        );
        assert_eq!(policy.classify(Some(1.), 1), Decision::InsufficientCoverage);
        assert_eq!(policy.classify(None, 3), Decision::InsufficientCoverage);
    }

    #[test]
    fn soft_criterion_flags_even_a_unanimous_item() {
        let mut units = textbook_units();
        for x in units.iter_mut().flatten().flatten() {
            *x /= 5.;
        }
        let report =
            assess_criterion(&units, Metric::Nominal, no_resampling(), Default::default()).unwrap();
        assert_eq!(report.decision, Decision::SoftReview);
        assert_eq!(report.items[0].decision, Decision::SoftReview);
        assert_eq!(report.items[11].decision, Decision::InsufficientCoverage);
    }

    #[test]
    fn split_and_variance_escalate_items_on_reliable_dimension() {
        let mut units = rated_pairs(&[[0., 0.], [1., 1.]].repeat(20));
        units.extend(rated_pairs(&[[0.2, 0.8], [0.25, 0.75], [0., 0.75]]));
        let report = assess_criterion(
            &units,
            Metric::Interval,
            no_resampling(),
            Default::default(),
        )
        .unwrap();
        assert_eq!(report.decision, Decision::AcceptConsensus);
        assert_eq!(report.items[0].decision, Decision::AcceptConsensus);
        let [split, soft, hard] = &report.items[40..] else {
            unreachable!()
        };
        close(split.variance.unwrap(), 0.09);
        assert!(split.bimodal);
        assert_eq!(split.decision, Decision::HardEscalateArbitrator);
        assert!(!soft.bimodal);
        assert_eq!(soft.decision, Decision::SoftReview);
        assert!(!hard.bimodal);
        assert_eq!(hard.decision, Decision::HardEscalateArbitrator);
    }

    #[test]
    fn unreliable_dimension_escalates_low_variance_items() {
        let units = rated_pairs(&[[0.45, 0.55], [0.55, 0.45]]);
        let report = assess_criterion(
            &units,
            Metric::Interval,
            no_resampling(),
            Default::default(),
        )
        .unwrap();
        assert_eq!(report.decision, Decision::HardEscalateArbitrator);
        assert!(report.items.iter().all(|i| i.decision == report.decision));
    }

    #[test]
    fn configured_coverage_is_stricter_than_pairability() {
        let units = [vec![Some(0.); 3], vec![Some(1.), None, Some(1.)]];
        let policy = EscalationPolicy {
            min_ratings: 3,
            ..Default::default()
        };
        let report = assess_criterion(&units, Metric::Ordinal, no_resampling(), policy).unwrap();
        assert_eq!(report.reliability.alpha, Some(1.));
        assert_eq!(report.decision, Decision::InsufficientCoverage);
        assert!(report.items.iter().all(|i| i.decision == report.decision));
    }

    #[test]
    fn invalid_thresholds_and_non_normalized_items_are_rejected() {
        let p = EscalationPolicy::default();
        for policy in [
            EscalationPolicy {
                min_ratings: 1,
                ..p
            },
            EscalationPolicy {
                review_alpha: 0.81,
                ..p
            },
            EscalationPolicy {
                hard_variance: 0.01,
                ..p
            },
            EscalationPolicy {
                pole_width: 0.5,
                ..p
            },
            EscalationPolicy {
                min_pole_fraction: f64::NAN,
                ..p
            },
        ] {
            assert_eq!(policy.validate(), Err(Error::InvalidConfig));
        }
        assert_eq!(
            assess_criterion(&textbook_units(), Metric::Nominal, no_resampling(), p),
            Err(Error::InvalidValue)
        );
    }
    fn drift_monitor() -> JudgeMonitor {
        JudgeMonitor::new(DriftConfig::default()).unwrap()
    }

    fn shadow_monitor() -> JudgeMonitor {
        let mut m = drift_monitor();
        for _ in 0..3 {
            m.update(&[(1., 0.)], None).unwrap();
        }
        assert_eq!(m.state(), JudgeState::Quarantined);
        m
    }

    #[test]
    fn drift_stable_noisy_calibration_stays_active() {
        let mut m = drift_monitor();
        for i in 0..500 {
            let residual = if i % 2 == 0 { 0.05 } else { -0.05 };
            let report = m.update(&[(0.5 + residual, 0.5)], Some(0.05)).unwrap();
            assert_eq!(report.state, JudgeState::Active);
            assert!(report.bias_chart.unwrap().cusum_alarm.is_none());
            assert!(!report.disagreement_chart.unwrap().ewma_alarm);
        }
        close(m.weight_factor(), 1.);
    }

    #[test]
    fn drift_measures_golden_bias_accuracy_and_brier() {
        let report = drift_monitor()
            .update(&[(0., 0.), (0.5, 1.), (1., 1.)], None)
            .unwrap();
        let stats = report.current;
        close(stats.bias.unwrap(), -1. / 6.);
        close(stats.accuracy.unwrap(), 2. / 3.);
        close(stats.brier.unwrap(), 1. / 12.);
        assert_eq!(stats, report.rolling);
        assert_eq!(stats.inversion_rate, None);
    }

    #[test]
    fn drift_distinguishes_compression_and_expansion_from_bias() {
        for (ratings, scale) in [
            ([(0.25, 0.), (0.75, 1.)], 0.5),
            ([(0., 0.25), (1., 0.75)], 2.),
            ([(0.5, 0.), (0.5, 1.)], 0.),
        ] {
            let stats = drift_monitor().update(&ratings, None).unwrap().current;
            close(stats.bias.unwrap(), 0.);
            close(stats.scale_ratio.unwrap(), scale);
        }
    }

    #[test]
    fn drift_constant_golden_targets_have_undefined_scale() {
        let stats = drift_monitor()
            .update(&[(0.2, 0.5), (0.8, 0.5)], None)
            .unwrap()
            .current;
        assert_eq!(stats.scale_ratio, None);
        close(stats.brier.unwrap(), 0.09);
    }

    #[test]
    fn drift_pools_single_anchors_across_rounds() {
        let mut m = drift_monitor();
        m.update(&[(0.25, 0.)], Some(0.25)).unwrap();
        m.update(&[(0.75, 1.)], None).unwrap();
        let r = m.update(&[(0.5, 0.5)], Some(0.)).unwrap();
        assert_eq!(r.current.scale_ratio, None);
        close(r.rolling.scale_ratio.unwrap(), 0.5);
        close(r.rolling.inversion_rate.unwrap(), 0.125);
        close(r.rolling.kendall_tau.unwrap(), 0.75);
    }

    #[test]
    fn drift_window_evicts_old_anchors_and_pools_by_count() {
        let mut m = JudgeMonitor::new(DriftConfig {
            window: 2,
            ..Default::default()
        })
        .unwrap();
        m.update(&[(1., 0.)], Some(1.)).unwrap();
        m.update(&[(0., 0.); 3], None).unwrap();
        let stats = m.update(&[(0., 1.)], Some(0.)).unwrap().rolling;
        assert_eq!(stats.anchors, 4);
        close(stats.bias.unwrap(), -0.25);
        close(stats.brier.unwrap(), 0.25);
        close(stats.accuracy.unwrap(), 0.75);
        close(stats.inversion_rate.unwrap(), 0.);
    }

    #[test]
    fn drift_cusum_retains_signed_severity_and_leniency() {
        for (rating, target, excursion) in [(0., 1., -0.9), (1., 0., 0.9)] {
            let mut m = drift_monitor();
            let reading = m
                .update(&[(rating, target)], None)
                .unwrap()
                .bias_chart
                .unwrap();
            close(reading.cusum_alarm.unwrap(), excursion);
            close(reading.ewma, (rating - target) * 0.5);
            assert!(reading.ewma_alarm);
            assert_eq!(m.state(), JudgeState::Active);
        }
    }

    #[test]
    fn drift_persistent_small_shift_trips_cusum_below_ewma_limit() {
        let mut m = JudgeMonitor::new(DriftConfig {
            cusum_slack: 0.0625,
            cusum_limit: 0.25,
            ..Default::default()
        })
        .unwrap();
        for round in 1..=5 {
            let report = m.update(&[(0.375, 0.5)], None).unwrap();
            let reading = report.bias_chart.unwrap();
            assert!(!reading.ewma_alarm);
            assert_eq!(reading.cusum_alarm, (round == 4).then_some(-0.25));
            assert_eq!(
                report.state,
                match round {
                    1..=3 => JudgeState::Active,
                    4 => JudgeState::Probation,
                    _ => JudgeState::Quarantined,
                }
            );
        }
    }

    #[test]
    fn drift_ewma_can_trigger_without_cusum() {
        let mut m = JudgeMonitor::new(DriftConfig {
            cusum_limit: 100.,
            ..Default::default()
        })
        .unwrap();
        for (expected, alarm) in [(0.125, false), (0.1875, true), (0.21875, true)] {
            let r = m.update(&[(0.75, 0.5)], None).unwrap().bias_chart.unwrap();
            assert_eq!(r.cusum_alarm, None);
            close(r.ewma, expected);
            assert_eq!(r.ewma_alarm, alarm);
        }
        assert_eq!(m.state(), JudgeState::Quarantined);
    }

    #[test]
    fn drift_severity_penalties_apply_to_the_next_round() {
        let mut m = drift_monitor();
        for (expected, factor) in [
            (JudgeState::Active, 1.),
            (JudgeState::Probation, 0.25),
            (JudgeState::Quarantined, 0.),
        ] {
            let before = m.state();
            let report = m.update(&[(0.1, 0.6), (0.2, 0.7)], Some(0.)).unwrap();
            assert_eq!(report.previous_state, before);
            assert_eq!(report.state, expected);
            close(m.weight_factor(), factor);
        }
    }

    #[test]
    fn drift_balanced_label_flip_detected_despite_zero_mean_bias() {
        let mut m = drift_monitor();
        for _ in 0..3 {
            let report = m.update(&[(0., 1.), (1., 0.)], None).unwrap();
            close(report.current.bias.unwrap(), 0.);
            close(report.current.brier.unwrap(), 1.);
            assert!(!report.bias_chart.unwrap().ewma_alarm);
            assert!(report.disagreement_chart.unwrap().ewma_alarm);
        }
        assert_eq!(m.state(), JudgeState::Quarantined);
    }

    #[test]
    fn drift_seeded_random_judge_quarantined_without_peer_scores() {
        let mut m = drift_monitor();
        let mut seed = 127_u32;
        for _ in 0..3 {
            let anchors: Vec<_> = (0..32)
                .map(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (f64::from(seed >> 31), f64::from(i % 2))
                })
                .collect();
            let r = m.update(&anchors, None).unwrap();
            assert!(r.current.brier.unwrap() >= 0.25);
        }
        assert_eq!(m.state(), JudgeState::Quarantined);
    }

    #[test]
    fn drift_only_rank_inversions_can_trigger_quarantine() {
        let mut m = drift_monitor();
        for _ in 0..3 {
            let r = m.update(&[], Some(1.)).unwrap();
            assert_eq!(r.bias_chart, None);
            assert_eq!(r.current.anchors, 0);
            close(r.current.kendall_tau.unwrap(), -1.);
            close(r.disagreement_chart.unwrap().cusum_alarm.unwrap(), 0.9);
        }
        assert_eq!(m.state(), JudgeState::Quarantined);
    }

    #[test]
    fn drift_isolated_outliers_do_not_change_weight() {
        let mut m = drift_monitor();
        for _ in 0..20 {
            for x in [1., 0.] {
                assert_eq!(
                    m.update(&[(x, 0.)], None).unwrap().state,
                    JudgeState::Active
                );
            }
        }
    }

    #[test]
    fn drift_missing_round_breaks_suspect_streak() {
        let mut m = drift_monitor();
        m.update(&[], Some(1.)).unwrap();
        let gap = m.update(&[], None).unwrap();
        assert_eq!(gap.suspect_streak, 0);
        assert_eq!(gap.disagreement_chart, None);
        assert_eq!(gap.current.inversion_rate, None);
        assert_eq!(m.update(&[], Some(1.)).unwrap().state, JudgeState::Active);
    }

    #[test]
    fn drift_quarantine_requires_consecutive_clean_shadow_rounds() {
        let mut m = shadow_monitor();
        for i in 1..=4 {
            let r = m.update(&[(0., 0.), (1., 1.)], Some(0.)).unwrap();
            assert_eq!(r.clean_streak, i);
            assert_eq!(
                r.state,
                match i {
                    1 | 2 => JudgeState::Quarantined,
                    3 => JudgeState::Reinstated,
                    _ => JudgeState::Active,
                }
            );
            close(m.weight_factor(), if i < 3 { 0. } else { 1. });
        }
    }

    #[test]
    fn drift_absent_golden_evidence_cannot_restore_voting_rights() {
        let mut m = shadow_monitor();
        for _ in 0..5 {
            m.update(&[(0., 0.)], None).unwrap();
            m.update(&[(0., 0.)], None).unwrap();
            let r = m.update(&[], Some(0.)).unwrap();
            assert_eq!(r.clean_streak, 0);
            assert_eq!(r.state, JudgeState::Quarantined);
        }
    }

    #[test]
    fn drift_relapse_restarts_cooldown() {
        let mut m = shadow_monitor();
        for x in [0., 0., 1., 0., 0.] {
            let r = m.update(&[(x, 0.)], None).unwrap();
            assert_eq!(r.state, JudgeState::Quarantined);
        }
        assert_eq!(
            m.update(&[(0., 0.)], None).unwrap().state,
            JudgeState::Reinstated
        );
    }

    #[test]
    fn drift_probation_can_end_without_quarantine() {
        let mut m = drift_monitor();
        for _ in 0..2 {
            m.update(&[], Some(1.)).unwrap();
        }
        assert_eq!(m.state(), JudgeState::Probation);
        for _ in 0..3 {
            m.update(&[(1., 1.)], None).unwrap();
        }
        assert_eq!(m.state(), JudgeState::Active);
        close(m.weight_factor(), 1.);
    }

    #[test]
    fn drift_respects_custom_latency_and_probation_weight() {
        let mut m = JudgeMonitor::new(DriftConfig {
            probation_rounds: 3,
            quarantine_rounds: 2,
            probation_weight: 0.4,
            recovery_rounds: 2,
            ..Default::default()
        })
        .unwrap();
        for factor in [1., 1., 0.4, 0.4, 0.] {
            m.update(&[], Some(1.)).unwrap();
            close(m.weight_factor(), factor);
        }
        m.update(&[(0., 0.)], None).unwrap();
        assert_eq!(
            m.update(&[(0., 0.)], None).unwrap().state,
            JudgeState::Reinstated
        );
    }

    #[test]
    fn drift_rejects_bad_limits_and_windows() {
        let cfg = DriftConfig::default();
        for invalid in [
            DriftConfig { window: 0, ..cfg },
            DriftConfig {
                probation_rounds: 0,
                ..cfg
            },
            DriftConfig {
                quarantine_rounds: 0,
                ..cfg
            },
            DriftConfig {
                recovery_rounds: 0,
                ..cfg
            },
            DriftConfig {
                probation_weight: 1.,
                ..cfg
            },
            DriftConfig {
                anchor_tolerance: -0.2,
                ..cfg
            },
            DriftConfig {
                cusum_limit: f64::NAN,
                ..cfg
            },
            DriftConfig {
                cusum_slack: -0.1,
                ..cfg
            },
            DriftConfig {
                ewma_alpha: 0.,
                ..cfg
            },
            DriftConfig {
                ewma_limit: f64::INFINITY,
                ..cfg
            },
        ] {
            assert!(matches!(
                JudgeMonitor::new(invalid),
                Err(Error::InvalidConfig)
            ));
        }
    }

    #[test]
    fn drift_invalid_observations_leave_monitor_unchanged() {
        let mut m = drift_monitor();
        m.update(&[], Some(1.)).unwrap();
        let mut baseline = m.clone();
        for x in [-0.01, 1.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                m.update(&[(0., 0.), (x, 0.)], None),
                Err(Error::InvalidValue)
            );
            assert_eq!(m.update(&[(0., x)], None), Err(Error::InvalidValue));
            assert_eq!(m.update(&[], Some(x)), Err(Error::InvalidValue));
        }
        assert_eq!(m.update(&[], Some(1.)), baseline.update(&[], Some(1.)));
    }

    #[test]
    fn tied_weight_is_rounded_only_after_pooling() {
        let tiny = f64::from_bits(1);
        let ballot = Ballot {
            weight: tiny,
            groups: vec![vec![0, 1]],
        };
        for (n, expected) in [(1, 0.), (2, tiny), (3, 2. * tiny), (5, 2. * tiny)] {
            let m = pairwise_matrix(2, &vec![ballot.clone(); n], TiePolicy::Half).unwrap();
            assert_eq!(m[0][1], expected);
            assert_eq!(m[1][0], expected);
        }
    }

    #[test]
    fn relocation_improves_an_order_with_no_better_reversal() {
        let m = vec![
            vec![0., 3., 2., 1., 0., 4.],
            vec![0., 0., 7., 2., 5., 1.],
            vec![4., 7., 0., 4., 7., 1.],
            vec![7., 0., 7., 0., 6., 7.],
            vec![0., 3., 6., 1., 0., 7.],
            vec![0., 5., 7., 5., 0., 0.],
        ];
        let initial = warm_start(&m, &[0, 1, 2, 3, 4, 5]);
        close(kemeny_distance(&m, &initial).unwrap(), 41.);
        for i in 0..6 {
            for j in i + 1..6 {
                let mut trial = initial.clone();
                trial[i..=j].reverse();
                assert!(kemeny_distance(&m, &trial).unwrap() >= 41.);
            }
        }
        let result = kemeny_heuristic(&m).unwrap();
        assert!(result.distance <= 38.);
        assert!(result.distance >= kemeny_exact(&m).unwrap().distance);
    }

    #[test]
    fn dense_fourteen_candidate_tournament_has_bounded_suffix_search() {
        // A regular 13-cycle plus a vertex that beats every other member.
        let mut m = vec![vec![0.; 14]; 14];
        for i in 0..13 {
            for step in 1..=6 {
                m[i][(i + step) % 13] = 1.;
            }
            if i % 2 == 0 {
                m[13][i] = 1.;
            } else {
                m[i][13] = 1.;
            }
        }
        let result = kemeny_exact(&m).unwrap();
        assert_eq!(result.proof.component_sizes, [14]);
        assert!(result.proof.nodes_explored < 1 << 14);
        assert!(result.proof.pruned > 0);
        assert!(result.proof.memo_hits > 0);
        assert_eq!(
            kemeny_distance(&m, &result.ranking).unwrap(),
            result.distance
        );
        assert!(result.distance <= kemeny_heuristic(&m).unwrap().distance);
    }

    #[test]
    fn small_votes_survive_large_weights_in_any_order() {
        let large = 2f64.powi(53);
        let mut ballots = [
            strict_vote(&[1, 0], large),
            strict_vote(&[1, 0], 1.),
            strict_vote(&[1, 0], 1.),
            strict_vote(&[0, 1], large),
        ];
        for _ in 0..4 {
            ballots.rotate_left(1);
            let votes = pairwise_matrix(2, &ballots, TiePolicy::Half).unwrap();
            assert_eq!(votes[1][0], large + 2.);
            let result = kemeny_exact(&votes).unwrap();
            assert_eq!(result.ranking, [1, 0]);
            assert_eq!(result.margin, Some(2.));
            let borda = weighted_borda(2, &ballots, BordaRule::Standard).unwrap();
            assert_eq!(borda.scores, [large, large + 2.]);
        }
    }

    #[test]
    fn subnormal_cycle_margin_survives_large_common_cost() {
        let tiny = f64::from_bits(1);
        let m = vec![
            vec![0., 1e150, 0.],
            vec![1e149, 0., tiny],
            vec![2. * tiny, 0., 0.],
        ];
        let result = kemeny_exact(&m).unwrap();
        assert_eq!(result.ranking, [2, 0, 1]);
        assert_eq!(result.distance, 1e149);
        assert_eq!(result.optimal_count, Some(1));
        assert_eq!(result.margin, Some(tiny));
        let heuristic = kemeny_heuristic(&m).unwrap();
        assert_eq!(heuristic.distance, heuristic.lower_bound);
        assert!(heuristic.gap_upper_bound >= tiny);
    }

    #[test]
    fn exact_sums_round_to_even_and_gap_rounds_outward() {
        let one = Total::new(1., 0);
        let half_ulp = Total::new(f64::EPSILON / 2., 0);
        let sticky = Total::new(f64::from_bits(1), 0);
        assert_eq!((one + half_ulp).value(0, false), Ok(1.));
        assert_eq!(
            (one + half_ulp + sticky).value(0, false),
            Ok(1. + f64::EPSILON)
        );
        assert_eq!((one + sticky).value(0, true), Ok(1. + f64::EPSILON));
        assert_eq!(
            (one + half_ulp + half_ulp + half_ulp).value(0, false),
            Ok(1. + 2. * f64::EPSILON)
        );
    }

    #[test]
    fn unrepresentable_votes_and_distance_return_errors() {
        let ballots = [
            strict_vote(&[1, 0], f64::MAX),
            strict_vote(&[1, 0], f64::MAX),
        ];
        assert_eq!(
            pairwise_matrix(2, &ballots, TiePolicy::Half),
            Err(Error::NumericalLimit)
        );
        assert_eq!(
            weighted_borda(2, &ballots, BordaRule::Standard),
            Err(Error::NumericalLimit)
        );
        let m = vec![
            vec![0., f64::MAX, 0.],
            vec![f64::MAX, 0., f64::MAX],
            vec![0., f64::MAX, 0.],
        ];
        assert_eq!(kemeny_exact(&m), Err(Error::NumericalLimit));
    }

    fn single(scores: &[f64]) -> Scorecard {
        Scorecard {
            scores: scores.iter().map(|&s| vec![Some(s)]).collect(),
            ranking: None,
        }
    }

    fn panel(weights: &[f64]) -> AdjudicationEngine {
        AdjudicationEngine::new(
            weights,
            AdjudicationConfig {
                bootstrap: no_resampling(),
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn reliable_panel_accepts_large_margin_and_flags_equality() {
        let card = single(&[0., 0.5, 1.]);
        let report = panel(&[1.; 3])
            .adjudicate(&vec![card.clone(); 3], &[])
            .unwrap();
        assert_eq!(report.composite.decision, Decision::AcceptConsensus);
        let top = report.top_pair.unwrap();
        assert_eq!((top.winner, top.challenger), (2, 1));
        assert_eq!((top.margin, top.flip_sensitivity), (3., 2.));
        assert!(!top.unstable);

        let report = panel(&[1.; 2])
            .adjudicate(&[card.clone(), card], &[])
            .unwrap();
        assert!(report.top_pair.unwrap().unstable);
        assert_eq!(report.criteria[0].decision, Decision::AcceptConsensus);
        assert_eq!(report.composite.decision, Decision::SoftReview);
        assert_eq!(
            report.composite.items[0].decision,
            Decision::AcceptConsensus
        );
        assert_eq!(report.composite.items[1].decision, Decision::SoftReview);
        assert_eq!(report.composite.items[2].decision, Decision::SoftReview);
    }

    #[test]
    fn flip_sensitivity_excludes_abstainers_and_challenger_votes() {
        let mut cards = vec![single(&[1., 0.]); 5];
        cards[3].ranking = Some(vec![vec![1], vec![0]]);
        cards[4].ranking = Some(vec![vec![1]]);
        let report = panel(&[1., 1., 1., 2., 50.])
            .adjudicate(&cards, &[])
            .unwrap();
        let top = report.top_pair.unwrap();
        assert_eq!(top.coverage, 4);
        assert_eq!((top.margin, top.flip_sensitivity), (1., 2.));
        assert!(top.unstable);
        assert_eq!(report.composite.decision, Decision::SoftReview);
    }

    #[test]
    fn high_weight_explicit_tie_can_break_consensus() {
        let mut cards = vec![single(&[1., 0.]); 4];
        cards[3].ranking = Some(vec![vec![1, 0]]);
        let top = panel(&[1., 1., 1., 4.])
            .adjudicate(&cards, &[])
            .unwrap()
            .top_pair
            .unwrap();
        assert_eq!((top.margin, top.flip_sensitivity), (3., 4.));
        assert!(top.unstable);
    }

    #[test]
    fn close_ranking_does_not_downgrade_hard_escalation() {
        let report = panel(&[1., 1.])
            .adjudicate(&[single(&[1., 0.]), single(&[0., 1.])], &[])
            .unwrap();
        assert!(report.top_pair.unwrap().unstable);
        assert_eq!(report.kemeny.optimal_count, Some(2));
        assert_eq!(report.composite.decision, Decision::HardEscalateArbitrator);
        assert!(report
            .composite
            .items
            .iter()
            .all(|i| i.bimodal && i.decision == Decision::HardEscalateArbitrator));
    }

    #[test]
    fn sparse_criteria_use_available_means_and_only_matched_anchors() {
        let config = AdjudicationConfig {
            metrics: vec![Metric::Nominal, Metric::Ratio],
            borda: BordaRule::Dowdall,
            bootstrap: no_resampling(),
            ..Default::default()
        };
        let mut engine = AdjudicationEngine::new(&[1., 2., 0.], config).unwrap();
        let a = Scorecard {
            scores: vec![
                vec![Some(1.), Some(0.)],
                vec![Some(0.), None],
                vec![None, Some(0.75)],
            ],
            ranking: None,
        };
        let mut b = a.clone();
        b.scores[1][1] = Some(0.);
        let golden = vec![vec![Some(1.), None], vec![None, Some(0.)], vec![None, None]];
        let report = engine.adjudicate(&[a.clone(), b, a], &golden).unwrap();
        assert_eq!(report.kemeny.ranking, [2, 0, 1]);
        assert_eq!(report.borda.scores, [1.5, 1., 3.]);
        assert_eq!(report.criteria.len(), 2);
        for criterion in &report.criteria {
            assert_eq!(criterion.reliability.pairable_ratings, 4);
            assert_eq!(criterion.reliability.alpha, Some(1.));
        }
        assert_eq!(report.composite.reliability.pairable_ratings, 6);
        assert_eq!(report.composite.reliability.alpha, Some(1.));
        assert_eq!(report.calibration[0].current.anchors, 1);
        assert_eq!(report.calibration[1].current.anchors, 2);
        assert_eq!(
            report.criteria[1].items[1].decision,
            Decision::InsufficientCoverage
        );
    }

    #[test]
    fn peer_ranking_really_leaves_the_dominant_judge_out() {
        let cards = [
            single(&[1., 0.5, 0.]),
            single(&[0., 0.5, 1.]),
            single(&[0., 0.5, 1.]),
        ];
        let report = panel(&[10., 1., 1.]).adjudicate(&cards, &[]).unwrap();
        assert_eq!(report.kemeny.ranking, [0, 1, 2]);
        assert_eq!(report.calibration[0].current.inversion_rate, Some(1.));
        assert_eq!(report.calibration[0].current.kendall_tau, Some(-1.));
    }

    #[test]
    fn rank_inversions_exclude_ties_and_unrated_pairs() {
        let peers = single(&[0., 0.5, 1., 0.]);
        let mut judge = peers.clone();
        judge.ranking = Some(vec![vec![1, 2], vec![0]]);
        let report = panel(&[1., 1., 1.])
            .adjudicate(&[judge, peers.clone(), peers], &[])
            .unwrap();
        assert_eq!(report.calibration[0].current.inversion_rate, Some(0.));
        let report = panel(&[1., 1.])
            .adjudicate(&[single(&[0., 1.]), single(&[0., 0.])], &[])
            .unwrap();
        assert_eq!(report.calibration[0].current.inversion_rate, None);
        assert_eq!(report.calibration[1].current.inversion_rate, None);
    }

    #[test]
    fn quarantine_excludes_flipped_judge_then_restores_after_clean_shadow_rounds() {
        let good = single(&[1., 0.5, 0.]);
        let bad = single(&[0., 0.5, 1.]);
        let mut cards = vec![good.clone(); 4];
        let mut engine = panel(&[1., 1., 1., 2.]);
        cards[3] = bad;
        for (i, (state, weight)) in [
            (JudgeState::Active, 2.),
            (JudgeState::Probation, 2.),
            (JudgeState::Quarantined, 0.5),
            (JudgeState::Quarantined, 0.),
            (JudgeState::Quarantined, 0.),
            (JudgeState::Quarantined, 0.),
            (JudgeState::Reinstated, 0.),
            (JudgeState::Active, 2.),
        ]
        .into_iter()
        .enumerate()
        {
            if i == 4 {
                cards[3] = good.clone();
            }
            let report = engine.adjudicate(&cards, &good.scores).unwrap();
            assert_eq!(report.round, i as u64 + 1);
            assert_eq!(report.effective_weights, [1., 1., 1., weight]);
            assert!(report.calibration[..3]
                .iter()
                .all(|r| r.state == JudgeState::Active));
            assert_eq!(report.calibration[3].state, state);
            assert_eq!(report.calibration[3].current.anchors, 3);
            assert_eq!(report.pairwise[2][0], if i < 4 { weight } else { 0. });
            assert_eq!(report.kemeny.distance, if i < 4 { 3. * weight } else { 0. });
            if weight == 0. {
                assert_eq!(report.criteria[0].reliability.pairable_ratings, 9);
                assert_eq!(report.composite.decision, Decision::AcceptConsensus);
                assert_eq!(report.borda.scores, [6., 3., 0.]);
            }
        }
    }

    #[test]
    fn golden_truth_protects_calibrated_peers_from_dominant_flipped_judge() {
        let good = single(&[1., 0.5, 0.]);
        let cards = [good.clone(), good.clone(), single(&[0., 0.5, 1.])];
        let mut engine = panel(&[1., 1., 20.]);
        for _ in 0..3 {
            let report = engine.adjudicate(&cards, &good.scores).unwrap();
            for judge in &report.calibration[..2] {
                assert_eq!(judge.current.inversion_rate, Some(1.));
                assert_eq!(judge.disagreement_chart.unwrap().observation, 0.);
                assert_eq!(judge.state, JudgeState::Active);
            }
        }
        let report = engine.adjudicate(&cards, &good.scores).unwrap();
        assert_eq!(report.effective_weights, [1., 1., 0.]);
        assert_eq!(report.kemeny.ranking, [0, 1, 2]);
    }

    #[test]
    fn partial_anchor_does_not_hide_unanchored_peer_inversions() {
        let good = single(&[1., 0.5, 0.]);
        let mut flipped = good.clone();
        flipped.ranking = Some(vec![vec![2], vec![1], vec![0]]);
        let golden = [vec![Some(1.)], vec![None], vec![None]];
        let mut engine = panel(&[1., 1., 1.]);
        let cards = [good.clone(), good, flipped];
        for _ in 0..3 {
            let report = engine.adjudicate(&cards, &golden).unwrap();
            assert_eq!(report.calibration[2].current.brier, Some(0.));
            assert_eq!(
                report.calibration[2]
                    .disagreement_chart
                    .unwrap()
                    .observation,
                1.
            );
        }
        assert_eq!(engine.monitors[2].state(), JudgeState::Quarantined);
    }

    #[test]
    fn quarantined_heavyweight_cannot_reverse_consensus() {
        let good = single(&[0.25, 0.]);
        let high = single(&[1., 0.75]);
        let mut engine = panel(&[1., 1., 20.]);
        for _ in 0..3 {
            engine
                .adjudicate(&[good.clone(), good.clone(), high.clone()], &good.scores)
                .unwrap();
        }
        let cards = [good.clone(), good.clone(), single(&[0., 1.])];
        let shadow = engine.adjudicate(&cards, &good.scores).unwrap();
        let fresh = panel(&[1., 1., 20.])
            .adjudicate(&cards, &good.scores)
            .unwrap();
        assert_eq!(fresh.kemeny.ranking, [1, 0]);
        assert_eq!(shadow.kemeny.ranking, [0, 1]);
        assert_eq!(shadow.calibration[2].current.inversion_rate, Some(1.));
        assert_eq!(shadow.effective_weights[2], 0.);
        assert_eq!(shadow.composite.reliability.alpha, Some(1.));
    }

    #[test]
    fn excluded_panel_reports_no_coverage_and_can_recover() {
        let gold = single(&[0., 1.]);
        let mut engine = panel(&[1.]);
        for _ in 0..3 {
            engine
                .adjudicate(&[single(&[1., 0.])], &gold.scores)
                .unwrap();
        }
        for _ in 0..3 {
            let r = engine
                .adjudicate(std::slice::from_ref(&gold), &gold.scores)
                .unwrap();
            assert_eq!(r.composite.decision, Decision::InsufficientCoverage);
            assert_eq!(r.effective_weights, [0.]);
            assert_eq!(r.calibration[0].current.inversion_rate, None);
            assert_eq!(r.kemeny.optimal_count, Some(2));
        }
        let r = engine
            .adjudicate(std::slice::from_ref(&gold), &gold.scores)
            .unwrap();
        assert_eq!(r.calibration[0].previous_state, JudgeState::Reinstated);
        assert_eq!(r.kemeny.ranking, [1, 0]);
    }

    #[test]
    fn deterministic_reports_round_trip_through_json() {
        let mut engine = AdjudicationEngine::new(&[1., 1., 1.], Default::default()).unwrap();
        let card = single(&[1., 0.]);
        let cards = vec![card.clone(); 3];
        let mut replay = engine.clone();
        for _ in 0..3 {
            let report = engine.adjudicate(&cards, &card.scores).unwrap();
            assert_eq!(report, replay.adjudicate(&cards, &card.scores).unwrap());
            assert!(report.composite.reliability.valid_samples > 0);
            let json = serde_json::to_string(&report).unwrap();
            assert_eq!(
                serde_json::from_str::<AdjudicationReport>(&json).unwrap(),
                report
            );
        }
    }

    #[test]
    fn one_item_has_no_margin_or_peer_pairs() {
        let report = panel(&[1.; 3])
            .adjudicate(&vec![single(&[0.]); 3], &[])
            .unwrap();
        assert_eq!(report.top_pair, None);
        assert_eq!(report.composite.decision, Decision::InsufficientCoverage);
        assert_eq!(report.calibration[0].current.inversion_rate, None);
    }

    #[test]
    fn oversize_weak_component_uses_labeled_fallback() {
        let report = panel(&[1.; 3])
            .adjudicate(&vec![single(&[0.5; 17]); 3], &[])
            .unwrap();
        assert!(!report.kemeny.exact);
        assert_eq!(report.kemeny.margin, None);
        close(report.kemeny.gap_upper_bound, 0.);
        assert_eq!(report.kemeny.ranking, (0..17).collect::<Vec<_>>());
    }

    #[test]
    fn malformed_round_does_not_advance_monitors_or_round_counter() {
        let mut engine = panel(&[1., 1.]);
        let valid = single(&[0., 1.]);
        let cards = [valid.clone(), valid.clone()];
        let golden = single(&[1., 0.]).scores;
        engine.adjudicate(&cards, &golden).unwrap();
        let mut baseline = engine.clone();
        for bad in [
            single(&[1.]),
            single(&[0., f64::NAN]),
            single(&[0., -0.1]),
            Scorecard {
                scores: vec![vec![None; 2]; 2],
                ranking: None,
            },
            Scorecard {
                scores: valid.scores.clone(),
                ranking: Some(vec![vec![2]]),
            },
        ] {
            assert!(engine.adjudicate(&[valid.clone(), bad], &golden).is_err());
        }
        assert!(engine.adjudicate(&[], &golden).is_err());
        assert!(engine.adjudicate(&cards, &[vec![None]]).is_err());
        assert!(engine
            .adjudicate(&cards, &[vec![None], vec![Some(1.1)]])
            .is_err());
        assert_eq!(
            engine.adjudicate(&cards, &golden),
            baseline.adjudicate(&cards, &golden)
        );
    }

    #[test]
    fn engine_rejects_bad_panel_or_configuration_at_construction() {
        for weights in [&[][..], &[-1.], &[1., f64::NAN]] {
            assert!(AdjudicationEngine::new(weights, Default::default()).is_err());
        }
        let cfg = AdjudicationConfig {
            metrics: vec![],
            ..Default::default()
        };
        assert!(AdjudicationEngine::new(&[1.], cfg).is_err());
    }
}
