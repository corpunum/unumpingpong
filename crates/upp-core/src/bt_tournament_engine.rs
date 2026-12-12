// SPDX-License-Identifier: Apache-2.0
//! Davidson ratings, Swiss rounds and seeded double elimination, all indexed from zero.

use crate::bradley_terry_elo::{
    add_edge, center, centered_inverse, delta, remainder, SCALE, TOL, Z95,
};
use crate::matchmaking_math::maximum_matching;
/// Win, draw or loss from the first player's perspective.
pub use crate::matchmaking_math::Outcome as MatchOutcome;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TournamentEngineError {
    InvalidSize,
    InvalidConfig,
    InvalidMatch,
    DisconnectedGraph,
    NonIdentifiable,
    NumericalLimit,
    NoEligibleBye,
    NoPairing,
    InvalidRound,
}
impl std::fmt::Display for TournamentEngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "tournament error: {self:?}")
    }
}
impl std::error::Error for TournamentEngineError {}
use TournamentEngineError as Error;

#[derive(Clone, Copy, Debug)]
pub struct BtdMatch {
    pub player_a: usize,
    pub player_b: usize,
    pub wins_a: f64,
    pub wins_b: f64,
    pub ties: f64,
}
impl BtdMatch {
    fn total(self) -> f64 {
        self.wins_a + self.wins_b + self.ties
    }
}
#[derive(Clone, Copy, Debug)]
pub struct BtdConfig {
    /// Each pair gets half this many wins on each side, no extra Davidson ties.
    pub prior_virtual_draws: f64,
    pub max_iters: usize,
    pub tol: f64,
    pub z_score: f64,
}
impl Default for BtdConfig {
    fn default() -> Self {
        Self {
            prior_virtual_draws: 0.,
            max_iters: 2000,
            tol: TOL,
            z_score: Z95,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BtdFit {
    pub theta: Vec<f64>,
    pub elo: Vec<f64>,
    pub nu: f64,
    pub theta_se: Vec<f64>,
    pub theta_ci: Vec<(f64, f64)>,
    pub nu_se: Option<f64>,
    pub nu_ci: Option<(f64, f64)>,
    pub log_likelihood: f64,
    /// Initial and successive full MM objectives, including virtual observations.
    pub log_likelihood_history: Vec<f64>,
    pub iterations: usize,
    pub converged: bool,
    /// Unconstrained skill diagonals in player order, then log-nu if estimated.
    pub fisher_info_diag: Vec<f64>,
}

// Divide all three weights by the larger strength before normalizing.
fn weights(a: f64, b: f64, nu: f64) -> (f64, f64, f64, f64) {
    let d = a - b;
    let x = d.min(0.).exp();
    let y = (-d).min(0.).exp();
    let t = nu * (-0.5 * d.abs()).exp();
    (x, t, y, x + y + t)
}

/// Returns (first wins, tie, second wins) for finite log skills and nonnegative nu.
pub fn btd_predict(theta_a: f64, theta_b: f64, nu: f64) -> (f64, f64, f64) {
    let (a, t, b, z) = weights(theta_a, theta_b, nu);
    (a / z, t / z, b / z)
}

fn likelihood(games: &[BtdMatch], x: &[f64], nu: f64) -> f64 {
    games
        .iter()
        .map(|g| {
            let (a, b) = (x[g.player_a], x[g.player_b]);
            let d = a - b;
            let z = weights(a, b, nu).3.ln();
            let ties = if g.ties > 0. {
                g.ties * (nu.ln() - 0.5 * d.abs() - z)
            } else {
                0.
            };
            g.wins_a * (d.min(0.) - z) + g.wins_b * ((-d).min(0.) - z) + ties
        })
        .sum()
}

// For tiny updates, evaluate the likelihood change directly. Subtract the
// mean logit increment m from every increment d. Then sum p(d-m)=0,
// so log E[exp(d)] = m + log1p(E[exp(d-m)-1-(d-m)]).
fn small_step_gain(games: &[BtdMatch], x: &[f64], y: &[f64], nu: f64, d_log_nu: f64) -> f64 {
    games
        .iter()
        .map(|g| {
            let (a, b) = (g.player_a, g.player_b);
            let (p, t, q) = btd_predict(x[a], x[b], nu);
            let d = 0.5 * ((y[a] - x[a]) - (y[b] - x[b]));
            let m = (p - q) * d + t * d_log_nu;
            let penalty =
                (p * remainder(d - m) + q * remainder(-d - m) + t * remainder(d_log_nu - m))
                    .ln_1p();
            let n = g.total();
            ((g.wins_a - n * p) - (g.wins_b - n * q)) * d + (g.ties - n * t) * d_log_nu
                - n * penalty
        })
        .sum()
}

fn identifiable(n: usize, games: &[BtdMatch], ties: bool) -> Result<(), Error> {
    for reverse in [false, true] {
        let mut adj = vec![Vec::new(); n];
        for g in games {
            let (a, b) = (g.player_a, g.player_b);
            for (i, j, w) in [(a, b, g.wins_a), (b, a, g.wins_b)] {
                if w + g.ties > 0. {
                    if reverse {
                        adj[j].push(i)
                    } else {
                        adj[i].push(j)
                    }
                }
            }
        }
        let mut seen = vec![false; n];
        let mut stack = vec![0];
        while let Some(i) = stack.pop() {
            if !seen[i] {
                seen[i] = true;
                stack.extend(&adj[i]);
            }
        }
        if seen.contains(&false) {
            return Err(Error::DisconnectedGraph);
        }
    }
    if !ties {
        return Ok(());
    }
    // A recession direction must maximize every observed outcome's logit.
    // Connectivity excludes pure skill drift. A tie excludes decreasing log-nu.
    // Normalize increasing log-nu to 1: wins require x_loser <= x_winner-2,
    // ties require |x_a-x_b| <= 2. Bellman-Ford feasibility means separation.
    let mut x = vec![0_i64; n];
    for _ in 0..n {
        let mut changed = false;
        for g in games {
            let (a, b) = (g.player_a, g.player_b);
            for (i, j, w) in [(a, b, g.wins_a), (b, a, g.wins_b)] {
                if w == 0. && g.ties == 0. {
                    continue;
                }
                let bound = x[i] + if w > 0. { -2 } else { 2 };
                if x[j] > bound {
                    x[j] = bound;
                    changed = true;
                }
            }
        }
        if !changed {
            return Err(Error::NonIdentifiable);
        }
    }
    Ok(())
}

// The negative Hessian is the sum of outcome feature covariances.
// In (skill difference, log-nu) the features are (±1/2,0) and (0,1).
fn information(games: &[BtdMatch], x: &[f64], nu: f64) -> Vec<Vec<f64>> {
    let off = usize::from(nu > 0.);
    let size = x.len() + off;
    let mut h = vec![vec![0.; size]; size];
    for g in games {
        let (a, b) = (g.player_a, g.player_b);
        let (p, t, q) = btd_predict(x[a], x[b], nu);
        let (i, j) = (a + off, b + off);
        add_edge(&mut h, i, j, g.total() * (p * q + 0.25 * t * (p + q)));
        if off > 0 {
            h[0][0] += g.total() * t * (p + q);
            let cross = 0.5 * g.total() * t * (q - p);
            for (k, v) in [(i, cross), (j, -cross)] {
                h[0][k] += v;
                h[k][0] += v;
            }
        }
    }
    h
}

// Tangent to -n log D at D_old gives -n D/D_old plus a constant.
// With nu fixed, sqrt(si sj) <= (si/r + r sj)/2, r=sqrt(old_i/old_j).
// Thus Q = sum_i A_i log si - B_i si + const, with old_i B_i equal
// to the expected fractional wins below. Maximizing gives si=A_i/B_i.
// Both bounds touch at the old point, so L(new)>=Q(new)>=Q(old)=L(old).
// Centering preserves L. Re-tangent at these NEW skills and OLD nu:
// Q = T log nu - nu sum n sqrt(si sj)/D + const. Its maximizer gives
// the second ratio below, with the same chain of inequalities.
fn mm_step(
    games: &[BtdMatch],
    points: &[f64],
    ties: f64,
    x: &[f64],
    nu: f64,
) -> Result<(Vec<f64>, f64), Error> {
    let mut expected = vec![0.; x.len()];
    for g in games {
        let (i, j) = (g.player_a, g.player_b);
        let (p, t, q) = btd_predict(x[i], x[j], nu);
        expected[i] += g.total() * (p + 0.5 * t);
        expected[j] += g.total() * (q + 0.5 * t);
    }
    let mut next: Vec<_> = x
        .iter()
        .zip(points)
        .zip(expected)
        .map(|((&v, &a), b)| v + (a / b).ln())
        .collect();
    center(&mut next);
    let next_nu = if ties == 0. {
        0.
    } else {
        let denom: f64 = games
            .iter()
            .map(|g| {
                let (a, b) = (next[g.player_a], next[g.player_b]);
                g.total() * (-0.5 * (a - b).abs()).exp() / weights(a, b, nu).3
            })
            .sum();
        ties / denom
    };
    if next.iter().any(|v| !v.is_finite()) || !next_nu.is_finite() || (ties > 0. && next_nu == 0.) {
        return Err(Error::NumericalLimit);
    }
    Ok((next, next_nu))
}

/// Fit by alternating exact Davidson MM updates. Tolerance applies to
/// centered log skills and log-nu. Inspect converged if the budget is small.
pub fn btd_fit(n: usize, matches: &[BtdMatch], config: BtdConfig) -> Result<BtdFit, Error> {
    if n < 2 || n.saturating_mul(n) > isize::MAX as usize / 8 {
        return Err(Error::InvalidSize);
    }
    let prior = config.prior_virtual_draws;
    if !prior.is_finite()
        || prior < 0.
        || config.max_iters == 0
        || [config.tol, config.z_score]
            .iter()
            .any(|&v| !v.is_finite() || v <= 0.)
    {
        return Err(Error::InvalidConfig);
    }
    let mut games = matches.to_vec();
    if prior > 0. {
        for i in 0..n {
            for j in 0..i {
                games.push(BtdMatch {
                    player_a: i,
                    player_b: j,
                    wins_a: prior / 2.,
                    wins_b: prior / 2.,
                    ties: 0.,
                });
            }
        }
    }
    let mut points = vec![0.; n];
    let mut ties = 0.;
    let mut total = 0.;
    for g in &games {
        let (a, b) = (g.player_a, g.player_b);
        if a >= n
            || b >= n
            || a == b
            || [g.wins_a, g.wins_b, g.ties]
                .iter()
                .any(|&v| !v.is_finite() || v < 0.)
        {
            return Err(Error::InvalidMatch);
        }
        points[a] += g.wins_a + 0.5 * g.ties;
        points[b] += g.wins_b + 0.5 * g.ties;
        total += g.total();
        ties += g.ties;
    }
    if !total.is_finite() {
        return Err(Error::NumericalLimit);
    }
    if prior == 0. {
        identifiable(n, &games, ties > 0.)?
    }
    let mut theta = vec![0.; n];
    let mut nu = f64::from(ties > 0.);
    let mut ll = likelihood(&games, &theta, nu);
    let mut history = vec![ll];
    let mut converged = false;
    for _ in 0..config.max_iters {
        let (next, new_nu) = mm_step(&games, &points, ties, &theta, nu)?;
        let d_log_nu = if ties > 0. { new_nu.ln() - nu.ln() } else { 0. };
        let change = d_log_nu.abs().max(delta(&theta, &next));
        let value = if change < 0.01 {
            ll + small_step_gain(&games, &theta, &next, nu, d_log_nu)
        } else {
            likelihood(&games, &next, new_nu)
        };
        if !value.is_finite() || value < ll - 1e-12 {
            return Err(Error::NumericalLimit);
        }
        ll = value;
        history.push(ll);
        converged = change <= config.tol;
        theta = next;
        nu = new_nu;
        if converged {
            break;
        }
    }
    let h = information(&games, &theta, nu);
    let off = usize::from(ties > 0.);
    let c = centered_inverse(&h, off).map_err(|_| Error::NumericalLimit)?;
    let se: Vec<_> = (off..h.len()).map(|i| c[i][i].sqrt()).collect();
    if (0..h.len()).any(|i| !c[i][i].is_finite() || c[i][i] <= 0.) {
        return Err(Error::NumericalLimit);
    }
    let z = config.z_score;
    let log_se = (off == 1).then(|| c[0][0].sqrt());
    Ok(BtdFit {
        elo: theta.iter().map(|v| v * SCALE).collect(),
        theta_ci: theta
            .iter()
            .zip(&se)
            .map(|(x, s)| (x - z * s, x + z * s))
            .collect(),
        theta,
        theta_se: se,
        nu,
        nu_se: log_se.map(|s| nu * s),
        nu_ci: log_se.map(|s| (nu * (-z * s).exp(), nu * (z * s).exp())),
        fisher_info_diag: (off..h.len()).chain(0..off).map(|i| h[i][i]).collect(),
        log_likelihood: ll,
        iterations: history.len() - 1,
        log_likelihood_history: history,
        converged,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwissPairing {
    /// One-based round number.
    pub round: usize,
    pub matches: Vec<(usize, usize)>,
    pub bye: Option<usize>,
}
#[derive(Default, Debug, Clone, PartialEq)]
pub struct SwissStanding {
    pub player: usize,
    pub score: f64,
    pub buchholz: f64,
    pub cut1_buchholz: f64,
    pub sonneborn_berger: f64,
    pub wins: usize,
    pub draws: usize,
    pub losses: usize,
    pub byes: usize,
}
#[derive(Debug, Clone)]
pub struct SwissRound {
    pub results: Vec<(usize, usize, MatchOutcome)>,
    pub bye: Option<usize>,
}
#[derive(Debug, Clone)]
pub struct SwissTournament {
    history: Vec<SwissRound>,
    white_minus_black: Vec<i32>,
}

impl SwissTournament {
    pub fn new(n: usize) -> Result<Self, Error> {
        if n < 2 || n > isize::MAX as usize / 4 {
            return Err(Error::InvalidSize);
        }
        Ok(Self {
            history: Vec::new(),
            white_minus_black: vec![0; n],
        })
    }
    pub fn history(&self) -> &[SwissRound] {
        &self.history
    }
    pub fn white_minus_black(&self, player: usize) -> i32 {
        self.white_minus_black[player]
    }

    /// Results are relative to the first (white) player. Accept externally
    /// paired rounds too, checking the entire roster before changing state.
    pub fn record_round(
        &mut self,
        results: &[(usize, usize, MatchOutcome)],
        bye: Option<usize>,
    ) -> Result<(), Error> {
        let n = self.white_minus_black.len();
        if results.len() != n / 2 || bye.is_some() != (n % 2 == 1) {
            return Err(Error::InvalidRound);
        }
        let mut seen = vec![false; n];
        for i in results.iter().flat_map(|&(a, b, _)| [a, b]).chain(bye) {
            if i >= n || seen[i] {
                return Err(Error::InvalidRound);
            }
            seen[i] = true;
        }
        for &(a, b, _) in results {
            self.white_minus_black[a] += 1;
            self.white_minus_black[b] -= 1;
        }
        self.history.push(SwissRound {
            results: results.to_vec(),
            bye,
        });
        Ok(())
    }

    /// Byes count for score only. Cut-1 removes the lowest actual opponent score.
    pub fn standings(&self) -> Vec<SwissStanding> {
        let n = self.white_minus_black.len();
        let mut table: Vec<_> = (0..n)
            .map(|player| SwissStanding {
                player,
                ..Default::default()
            })
            .collect();
        let mut opponents = vec![Vec::new(); n];
        for r in &self.history {
            if let Some(i) = r.bye {
                table[i].byes += 1;
                table[i].score += 1.;
            }
            for &(a, b, result) in &r.results {
                let points = match result {
                    MatchOutcome::Win => {
                        table[a].wins += 1;
                        table[b].losses += 1;
                        1.
                    }
                    MatchOutcome::Loss => {
                        table[b].wins += 1;
                        table[a].losses += 1;
                        0.
                    }
                    MatchOutcome::Draw => {
                        table[a].draws += 1;
                        table[b].draws += 1;
                        0.5
                    }
                };
                table[a].score += points;
                table[b].score += 1. - points;
                opponents[a].push((b, points));
                opponents[b].push((a, 1. - points));
            }
        }
        for (i, games) in opponents.iter().enumerate() {
            let mut lowest = f64::INFINITY;
            for &(j, points) in games {
                let score = table[j].score;
                lowest = lowest.min(score);
                table[i].buchholz += score;
                table[i].sonneborn_berger += points * score;
            }
            if !games.is_empty() {
                table[i].cut1_buchholz = table[i].buchholz - lowest;
            }
        }
        table.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(b.buchholz.total_cmp(&a.buchholz))
                .then(b.cut1_buchholz.total_cmp(&a.cut1_buchholz))
                .then(b.sonneborn_berger.total_cmp(&a.sonneborn_berger))
                .then(b.wins.cmp(&a.wins))
                .then(a.player.cmp(&b.player))
        });
        table
    }

    /// Exact matching minimizes squared rank gaps plus squared score gaps
    /// (in half-points). The shared subset solver is exponential in the worst case.
    pub fn pair_next_round(&self) -> Result<SwissPairing, Error> {
        let mut field = self.standings();
        let bye = if field.len() % 2 == 1 {
            let k = field
                .iter()
                .rposition(|p| p.byes == 0)
                .ok_or(Error::NoEligibleBye)?;
            Some(field.remove(k).player)
        } else {
            None
        };
        let n = field.len();
        let mut rank = vec![None; self.white_minus_black.len()];
        for (k, p) in field.iter().enumerate() {
            rank[p.player] = Some(k);
        }
        let mut edges = vec![vec![None; n]; n];
        // Shift costs to nonnegative weights. Every perfect matching gets
        // the same total shift. Player IDs resolve equal total weights.
        let shift = (n as f64).powi(2) + (2. * self.history.len() as f64).powi(2);
        for i in 0..n {
            for j in 0..i {
                let cost =
                    ((i - j) as f64).powi(2) + (2. * (field[i].score - field[j].score)).powi(2);
                edges[i][j] = Some(shift - cost);
                edges[j][i] = edges[i][j];
            }
        }
        for r in &self.history {
            for &(a, b, _) in &r.results {
                if let (Some(i), Some(j)) = (rank[a], rank[b]) {
                    edges[i][j] = None;
                    edges[j][i] = None;
                }
            }
        }
        let ids: Vec<_> = field.iter().map(|p| p.player).collect();
        let pairs = maximum_matching(&edges, Some(&ids));
        if pairs.len() != n / 2 {
            return Err(Error::NoPairing);
        }
        let matches = pairs
            .into_iter()
            .map(|(i, j)| {
                let (a, b) = (field[i].player, field[j].player);
                if (self.white_minus_black[a], a) < (self.white_minus_black[b], b) {
                    (a, b)
                } else {
                    (b, a)
                }
            })
            .collect();
        Ok(SwissPairing {
            round: self.history.len() + 1,
            matches,
            bye,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BracketStage {
    Winners,
    Losers,
    GrandFinal,
    Reset,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BracketMatch {
    pub match_id: usize,
    pub stage: BracketStage,
    pub round: usize,
    pub player_a: usize,
    pub player_b: usize,
}
#[derive(Clone, Copy, Debug)]
enum Slot {
    Seed(usize),
    Winner(usize),
    Loser(usize),
}
#[derive(Clone, Debug)]
struct Node {
    stage: BracketStage,
    round: usize,
    inputs: [Slot; 2],
    // None means unresolved. A resolved bye can have no loser or even no winner.
    result: Option<(Option<usize>, Option<usize>)>,
}
#[derive(Clone, Debug)]
pub struct DoubleEliminationBracket {
    nodes: Vec<Node>,
    losses: Vec<usize>,
    champion: Option<usize>,
}
impl DoubleEliminationBracket {
    pub fn new(n_players: usize) -> Result<Self, Error> {
        use BracketStage::*;
        if n_players < 2 || n_players > isize::MAX as usize / (4 * std::mem::size_of::<Node>()) {
            return Err(Error::InvalidSize);
        }
        let size = n_players.next_power_of_two();
        let mut seeds = vec![0];
        while seeds.len() < size {
            let last = 2 * seeds.len() - 1;
            seeds = seeds.into_iter().flat_map(|i| [i, last - i]).collect();
        }
        let mut bracket = Self {
            nodes: Vec::new(),
            losses: vec![0; n_players],
            champion: None,
        };
        let mut upper: Vec<_> = seeds.into_iter().map(Slot::Seed).collect();
        let mut lower = Vec::new();
        let mut round = 1;
        while upper.len() > 1 {
            upper = bracket.pair(&upper, Winners, round);
            let mut drops: Vec<_> = upper
                .iter()
                .map(|&s| {
                    let Slot::Winner(id) = s else { unreachable!() };
                    Slot::Loser(id)
                })
                .collect();
            if round == 1 {
                lower = drops;
            } else {
                let survivors = bracket.pair(&lower, Losers, 2 * round - 3);
                // Cross halves before each injection to separate recent opponents.
                drops.reverse();
                lower = survivors
                    .into_iter()
                    .zip(drops)
                    .map(|(a, b)| bracket.push(Losers, 2 * round - 2, [a, b]))
                    .collect();
            }
            round += 1;
        }
        bracket.push(GrandFinal, 1, [upper[0], lower[0]]);
        bracket.advance();
        Ok(bracket)
    }
    fn push(&mut self, stage: BracketStage, round: usize, inputs: [Slot; 2]) -> Slot {
        let id = self.nodes.len();
        self.nodes.push(Node {
            stage,
            round,
            inputs,
            result: None,
        });
        Slot::Winner(id)
    }
    fn pair(&mut self, slots: &[Slot], stage: BracketStage, round: usize) -> Vec<Slot> {
        slots
            .chunks_exact(2)
            .map(|p| self.push(stage, round, [p[0], p[1]]))
            .collect()
    }
    fn resolve(&self, s: Slot) -> Option<Option<usize>> {
        match s {
            Slot::Seed(i) => Some((i < self.losses.len()).then_some(i)),
            Slot::Winner(i) => Some(self.nodes[i].result?.0),
            Slot::Loser(i) => Some(self.nodes[i].result?.1),
        }
    }
    // Topological construction means one pass propagates every automatic bye.
    fn advance(&mut self) {
        for i in 0..self.nodes.len() {
            let node = &self.nodes[i];
            if node.result.is_some() {
                continue;
            }
            let [a, b] = node.inputs.map(|s| self.resolve(s));
            if let (Some(x), Some(y)) = (a, b) {
                if x.is_none() || y.is_none() {
                    self.nodes[i].result = Some((x.or(y), None));
                }
            }
        }
    }
    fn pending(&self, match_id: usize) -> Option<BracketMatch> {
        let node = self.nodes.get(match_id)?;
        if node.result.is_some() {
            return None;
        }
        let [a, b] = node.inputs;
        Some(BracketMatch {
            match_id,
            stage: node.stage,
            round: node.round,
            player_a: self.resolve(a)??,
            player_b: self.resolve(b)??,
        })
    }
    pub fn pending_matches(&self) -> Vec<BracketMatch> {
        (0..self.nodes.len())
            .filter_map(|i| self.pending(i))
            .collect()
    }
    pub fn record_match(&mut self, match_id: usize, winner: usize) -> Result<(), Error> {
        let m = self.pending(match_id).ok_or(Error::InvalidMatch)?;
        let loser = if winner == m.player_a {
            m.player_b
        } else if winner == m.player_b {
            m.player_a
        } else {
            return Err(Error::InvalidMatch);
        };
        self.nodes[match_id].result = Some((Some(winner), Some(loser)));
        self.losses[loser] += 1;
        match m.stage {
            BracketStage::GrandFinal if winner == m.player_b => {
                self.push(
                    BracketStage::Reset,
                    2,
                    [Slot::Seed(loser), Slot::Seed(winner)],
                );
            }
            BracketStage::GrandFinal | BracketStage::Reset => self.champion = Some(winner),
            _ => self.advance(),
        }
        Ok(())
    }
    pub fn is_complete(&self) -> bool {
        self.champion.is_some()
    }
    pub fn champion(&self) -> Option<usize> {
        self.champion
    }
    pub fn losses(&self, player: usize) -> usize {
        self.losses[player]
    }
    /// Later elimination rounds rank higher. Equal places use ascending seed.
    pub fn final_standings(&self) -> Option<Vec<usize>> {
        let mut order = vec![self.champion?];
        let mut eliminated = Vec::new();
        for node in &self.nodes {
            let Some((_, Some(loser))) = node.result else {
                continue;
            };
            match node.stage {
                BracketStage::Losers => eliminated.push((std::cmp::Reverse(node.round), loser)),
                BracketStage::GrandFinal | BracketStage::Reset
                    if self.losses[loser] == 2 && !order.contains(&loser) =>
                {
                    order.push(loser)
                }
                _ => {}
            }
        }
        eliminated.sort_unstable();
        order.extend(eliminated.into_iter().map(|(_, i)| i));
        Some(order)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MatchOutcome::{Draw, Loss, Win};
    fn game(player_a: usize, player_b: usize, wins_a: f64, wins_b: f64, ties: f64) -> BtdMatch {
        BtdMatch {
            player_a,
            player_b,
            wins_a,
            wins_b,
            ties,
        }
    }
    fn close(a: f64, b: f64, tol: f64) {
        assert!((a - b).abs() < tol, "{a} vs {b}")
    }
    fn expected(x: &[f64], nu: f64, k: f64) -> Vec<BtdMatch> {
        let mut games = Vec::new();
        for i in 0..x.len() {
            for j in 0..i {
                let (p, t, q) = btd_predict(x[i], x[j], nu);
                games.push(game(i, j, k * p, k * q, k * t));
            }
        }
        games
    }
    fn monotone(games: &[BtdMatch]) {
        let fit = btd_fit(3, games, BtdConfig::default()).unwrap();
        assert!(fit.converged && fit.iterations > 1);
        assert_eq!(fit.log_likelihood_history.len(), fit.iterations + 1);
        let mut points = [0.; 3];
        let mut ties = 0.;
        for g in games {
            points[g.player_a] += g.wins_a + g.ties / 2.;
            points[g.player_b] += g.wins_b + g.ties / 2.;
            ties += g.ties;
        }
        let mut x = vec![0.; 3];
        let mut nu = 1.;
        for w in fit.log_likelihood_history.windows(2) {
            assert!(w[1] >= w[0] - 1e-12);
            let (y, v) = mm_step(games, &points, ties, &x, nu).unwrap();
            let mid = likelihood(games, &y, nu);
            assert!(mid >= likelihood(games, &x, nu) - 1e-12);
            assert!(likelihood(games, &y, v) >= mid - 1e-12);
            close(likelihood(games, &y, v), w[1], 1e-12);
            x = y;
            nu = v;
        }
    }
    #[test]
    fn asymmetric_half_steps() {
        monotone(&[
            game(0, 1, 25., 1., 2.),
            game(2, 0, 3., 8., 1.),
            game(1, 2, 9., 0., 4.),
        ])
    }
    #[test]
    fn tie_heavy_half_steps() {
        monotone(&[
            game(0, 1, 2., 1., 40.),
            game(2, 0, 1., 4., 33.),
            game(1, 2, 3., 2., 50.),
        ])
    }
    #[test]
    fn simplex_and_symmetry() {
        for d in [-2000., -12., -0.1, 0., 0.3, 10., 1800.] {
            for v in [0., 0.01, 2., 1e150] {
                let (a, t, b) = btd_predict(d, 0., v);
                assert_eq!((b, t, a), btd_predict(0., d, v));
                assert!(a >= 0. && t >= 0. && b >= 0.);
                close(a + t + b, 1., 4e-16);
            }
        }
    }
    #[test]
    fn no_ties_is_bradley_terry() {
        let f = btd_fit(2, &[game(0, 1, 3., 1., 0.)], Default::default()).unwrap();
        assert_eq!((f.nu, f.nu_ci, f.nu_se), (0., None, None));
        close(f.theta[0] - f.theta[1], 3_f64.ln(), 1e-11);
        for d in [-4., 0., 1.5, 7.] {
            close(btd_predict(d, 0., 0.).0, 1. / (1. + (-d).exp()), 2e-16)
        }
    }
    #[test]
    fn large_counts_preserve_likelihood() {
        let games = expected(&[-1., 0.2, 0.8], 3.7, 1e10);
        let fit = btd_fit(3, &games, Default::default()).unwrap();
        assert!(fit.converged);
        assert!(fit
            .log_likelihood_history
            .windows(2)
            .all(|w| w[1] >= w[0] - 1e-12));
        close(
            fit.log_likelihood,
            likelihood(&games, &fit.theta, fit.nu),
            1e-4,
        );
    }
    #[test]
    fn planted_parameters() {
        let x = [-1.3, -0.5, 0.2, 0.6, 1.];
        for nu in [0.05, 1., 7.] {
            let f = btd_fit(5, &expected(&x, nu, 1000.), Default::default()).unwrap();
            assert!(f.converged);
            assert!(delta(&x, &f.theta) < 1e-6);
            close(f.nu, nu, 1e-6);
            close(f.theta.iter().sum(), 0., 1e-14);
            close(f.elo[0], x[0] * SCALE, 1e-6);
        }
    }
    #[test]
    fn fisher_matches_negative_hessian() {
        let games = expected(&[-0.4, 0.1, 0.3], 1.4, 20.);
        let x = [0.6, -0.8, 0.2];
        let h = information(&games, &x, 1.2);
        let c = centered_inverse(&h, 1).unwrap();
        for i in 0..4 {
            assert!(c[i][i] > 0. && c[i][i].is_finite());
            for j in 0..4 {
                assert_eq!(h[i][j], h[j][i]);
                let eval = |a: f64, b: f64| {
                    let mut v = [1.2_f64.ln(), x[0], x[1], x[2]];
                    v[i] += a;
                    v[j] += b;
                    likelihood(&games, &v[1..], v[0].exp())
                };
                let e = 0.0002;
                let num = (eval(e, -e) + eval(-e, e) - eval(e, e) - eval(-e, -e)) / (4. * e * e);
                close(h[i][j], num, 2e-6);
                let product = (0..4).map(|k| h[i][k] * c[k][j]).sum();
                close(
                    product,
                    f64::from(i == j) - if i > 0 && j > 0 { 1. / 3. } else { 0. },
                    1e-12,
                );
            }
        }
    }
    #[test]
    fn exact_two_player_uncertainty() {
        let f = btd_fit(2, &[game(0, 1, 30., 10., 20.)], Default::default()).unwrap();
        let var = 0.25 * (1. / 30. + 1. / 10.);
        for s in f.theta_se {
            close(s * s, var, 1e-10)
        }
        close((f.nu_se.unwrap() / f.nu).powi(2), 1. / 20. + var, 1e-10);
    }
    #[test]
    fn information_scales_with_counts() {
        let fit = |k| btd_fit(3, &expected(&[-1., 0., 1.], 0.7, k), Default::default()).unwrap();
        let (a, b) = (fit(80.), fit(720.));
        for i in 0..3 {
            assert!(a.theta_se[i].is_finite() && a.theta_se[i] > 0.);
            let width = |f: &BtdFit| f.theta_ci[i].1 - f.theta_ci[i].0;
            close(width(&a) / width(&b), 3., 1e-10);
        }
        close(a.nu_se.unwrap() / b.nu_se.unwrap(), 3., 1e-10);
        let width = |f: &BtdFit| {
            let (l, r) = f.nu_ci.unwrap();
            (r / l).ln()
        };
        close(width(&a) / width(&b), 3., 1e-10);
    }
    #[test]
    fn disconnected_regularization() {
        let g = [game(0, 1, 3., 1., 2.)];
        assert_eq!(
            btd_fit(3, &g, Default::default()).unwrap_err(),
            Error::DisconnectedGraph
        );
        let cfg = BtdConfig {
            prior_virtual_draws: 1.,
            ..Default::default()
        };
        let f = btd_fit(3, &g, cfg).unwrap();
        assert!(f.converged && f.theta[0] > f.theta[2] && f.theta[2] > f.theta[1]);
        let empty = btd_fit(4, &[], cfg).unwrap();
        assert_eq!(empty.theta, vec![0.; 4]);
        assert_eq!(empty.nu, 0.);
    }
    #[test]
    fn rejects_separation() {
        for w in [0., 1.] {
            assert_eq!(
                btd_fit(2, &[game(0, 1, w, 0., 3.)], Default::default()).unwrap_err(),
                Error::NonIdentifiable
            );
        }
        assert_eq!(
            btd_fit(2, &[game(1, 0, 1., 0., 0.)], Default::default()).unwrap_err(),
            Error::DisconnectedGraph
        );
    }
    #[test]
    fn invalid_inputs_and_iteration_budget() {
        for g in [
            game(0, 2, 1., 0., 0.),
            game(1, 1, 2., 2., 0.),
            game(0, 1, -1., 1., 2.),
            game(0, 1, 1., 1., f64::NAN),
        ] {
            assert_eq!(
                btd_fit(2, &[g], Default::default()).unwrap_err(),
                Error::InvalidMatch
            );
        }
        let f = btd_fit(
            2,
            &[game(0, 1, 5., 1., 3.)],
            BtdConfig {
                max_iters: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!f.converged);
        assert_eq!(f.iterations, 1);
    }

    fn swiss(n: usize) {
        let mut s = SwissTournament::new(n).unwrap();
        let mut played = std::collections::BTreeSet::new();
        let mut byes = std::collections::BTreeSet::new();
        for round in 1..=n.next_power_of_two().ilog2() as usize {
            let p = s.pair_next_round().unwrap();
            assert_eq!(p, s.pair_next_round().unwrap());
            assert_eq!(p.round, round);
            if n % 2 == 1 {
                let last = s
                    .standings()
                    .into_iter()
                    .rev()
                    .find(|v| v.byes == 0)
                    .unwrap();
                assert_eq!(p.bye, Some(last.player));
                assert!(byes.insert(last.player));
            }
            let mut results = Vec::new();
            for (i, j) in p.matches {
                assert!(played.insert((i.min(j), i.max(j))));
                assert!(s.white_minus_black(i) <= s.white_minus_black(j));
                results.push((i, j, [Win, Draw, Loss][(i + j + round) % 3]));
            }
            s.record_round(&results, p.bye).unwrap();
        }
        assert_eq!(
            s.standings().iter().map(|v| v.score).sum::<f64>(),
            (n.div_ceil(2) * s.history().len()) as f64
        );
    }
    #[test]
    fn swiss_eight() {
        swiss(8)
    }
    #[test]
    fn swiss_twelve() {
        swiss(12)
    }
    #[test]
    fn swiss_seven() {
        swiss(7)
    }
    #[test]
    fn swiss_nine() {
        swiss(9)
    }
    #[test]
    fn exhausted_byes_and_rematches() {
        let mut s = SwissTournament::new(3).unwrap();
        for _ in 0..3 {
            let p = s.pair_next_round().unwrap();
            let (a, b) = p.matches[0];
            s.record_round(&[(a, b, Draw)], p.bye).unwrap();
        }
        assert!(s.standings().iter().all(|v| v.byes == 1));
        assert_eq!(s.pair_next_round(), Err(Error::NoEligibleBye));
        let mut s = SwissTournament::new(2).unwrap();
        s.record_round(&[(0, 1, Win)], None).unwrap();
        assert_eq!(s.pair_next_round(), Err(Error::NoPairing));
    }
    #[test]
    fn invalid_round_is_atomic() {
        let mut s = SwissTournament::new(5).unwrap();
        for bye in [None, Some(3), Some(6)] {
            assert!(s.record_round(&[(0, 1, Win), (2, 3, Loss)], bye).is_err());
        }
        assert!(s
            .record_round(&[(0, 1, Win), (1, 3, Draw)], Some(4))
            .is_err());
        assert!(s.record_round(&[(0, 1, Win)], Some(4)).is_err());
        assert!(s.history().is_empty());
        assert_eq!(s.white_minus_black(0), 0);
    }
    #[test]
    fn hand_scored_standings() {
        let mut s = SwissTournament::new(4).unwrap();
        s.record_round(&[(0, 1, Win), (2, 3, Draw)], None).unwrap();
        s.record_round(&[(0, 2, Draw), (1, 3, Win)], None).unwrap();
        // Scores 1.5, 1, 1, 0.5. Players 1 and 2 have identical opponents.
        let rows = s.standings();
        let stats: Vec<_> = rows
            .iter()
            .map(|v| {
                (
                    v.player,
                    v.score,
                    v.buchholz,
                    v.cut1_buchholz,
                    v.sonneborn_berger,
                )
            })
            .collect();
        assert_eq!(
            stats,
            vec![
                (0, 1.5, 2., 1., 1.5),
                (2, 1., 2., 1.5, 1.),
                (1, 1., 2., 1.5, 0.5),
                (3, 0.5, 2., 1., 0.5)
            ]
        );
    }
    #[test]
    fn minimum_cost_round() {
        let mut s = SwissTournament::new(6).unwrap();
        assert_eq!(
            s.pair_next_round().unwrap().matches,
            vec![(0, 1), (2, 3), (4, 5)]
        );
        s.record_round(&[(0, 1, Draw), (2, 3, Draw), (4, 5, Draw)], None)
            .unwrap();
        let p = s.pair_next_round().unwrap();
        let cost: usize = p.matches.iter().map(|&(i, j)| i.abs_diff(j).pow(2)).sum();
        // (0,2), (1,4), (3,5) costs 17. (0,2), (1,3) leaves a rematch.
        assert_eq!(cost, 17);
    }

    fn bracket_run(n: usize, reset: bool, upper_wins_reset: bool) {
        let mut b = DoubleEliminationBracket::new(n).unwrap();
        assert!(b.final_standings().is_none());
        let mut count = 0;
        let mut resets = 0;
        while !b.is_complete() {
            let m = b.pending_matches().pop().unwrap();
            assert_ne!(m.player_a, m.player_b);
            let winner = match m.stage {
                BracketStage::GrandFinal => {
                    assert_eq!(b.losses(m.player_a), 0);
                    assert_eq!(b.losses(m.player_b), 1);
                    if reset {
                        m.player_b
                    } else {
                        m.player_a
                    }
                }
                BracketStage::Reset => {
                    resets += 1;
                    assert_eq!((b.losses(m.player_a), b.losses(m.player_b)), (1, 1));
                    if upper_wins_reset {
                        m.player_a
                    } else {
                        m.player_b
                    }
                }
                _ => m.player_a.min(m.player_b),
            };
            b.record_match(m.match_id, winner).unwrap();
            count += 1;
        }
        assert!(b.pending_matches().is_empty());
        assert_eq!(resets, usize::from(reset));
        assert_eq!(count, 2 * n - 2 + resets);
        let champion = usize::from(reset && !upper_wins_reset);
        assert_eq!(b.champion(), Some(champion));
        let mut order = b.final_standings().unwrap();
        assert_eq!(order[0], champion);
        assert_eq!(order[1], 1 - champion);
        order.sort_unstable();
        assert_eq!(order, (0..n).collect::<Vec<_>>());
        for i in order {
            assert_eq!(b.losses(i), if i == champion { resets } else { 2 });
        }
    }
    fn finals(n: usize) {
        bracket_run(n, false, false);
        bracket_run(n, true, false);
        bracket_run(n, true, true);
    }
    #[test]
    fn four_seeds() {
        finals(4)
    }
    #[test]
    fn eight_seeds() {
        finals(8)
    }
    #[test]
    fn five_seeds() {
        finals(5)
    }
    #[test]
    fn six_seeds() {
        finals(6)
    }
    #[test]
    fn two_seeds() {
        finals(2)
    }
    #[test]
    fn bye_seeding_and_invalid_winner() {
        for n in 3..=33 {
            let mut b = DoubleEliminationBracket::new(n).unwrap();
            let pending = b.pending_matches();
            let size = n.next_power_of_two();
            for m in pending.iter().filter(|m| m.round == 1) {
                assert_eq!(m.player_a + m.player_b, size - 1);
                assert!(m.player_a >= size - n && m.player_b >= size - n);
            }
            let m = pending[0];
            assert!(b.record_match(m.match_id, n).is_err());
            assert_eq!(b.pending_matches(), pending);
            b.record_match(m.match_id, m.player_a).unwrap();
            assert!(b.record_match(m.match_id, m.player_a).is_err());
            assert_eq!(b.losses(m.player_b), 1);
            finals(n);
        }
    }
    #[test]
    fn cross_seeded_drops() {
        let mut b = DoubleEliminationBracket::new(8).unwrap();
        let mut played = Vec::new();
        loop {
            let m = b.pending_matches()[0];
            if m.stage == BracketStage::Losers && m.round == 2 {
                for p in b
                    .pending_matches()
                    .iter()
                    .filter(|p| p.stage == BracketStage::Losers)
                {
                    assert!(
                        !played.contains(&(p.player_a.min(p.player_b), p.player_a.max(p.player_b)))
                    );
                }
                break;
            }
            let winner = m.player_a.min(m.player_b);
            played.push((winner, m.player_a.max(m.player_b)));
            b.record_match(m.match_id, winner).unwrap();
        }
    }
    #[test]
    fn swiss_to_davidson() {
        let n = 8;
        let mut games = Vec::new();
        let mut s = SwissTournament::new(n).unwrap();
        // Deterministic stratified sample of 201 outcomes per scheduled pair.
        // The median outcome scores the Swiss board, all samples inform the fit.
        for _ in 0..3 {
            let mut results = Vec::new();
            for (i, j) in s.pair_next_round().unwrap().matches {
                let skill = |i: usize| 1.4 - 0.4 * i as f64;
                let (p, t, _) = btd_predict(skill(i), skill(j), 0.6);
                let mut g = game(i, j, 0., 0., 0.);
                for k in 0..201 {
                    let u = (k as f64 + 0.5) / 201.;
                    let result = if u < p {
                        g.wins_a += 1.;
                        Win
                    } else if u < p + t {
                        g.ties += 1.;
                        Draw
                    } else {
                        g.wins_b += 1.;
                        Loss
                    };
                    if k == 100 {
                        results.push((i, j, result));
                    }
                }
                games.push(g);
            }
            s.record_round(&results, None).unwrap();
        }
        let f = btd_fit(n, &games, Default::default()).unwrap();
        assert!(f.converged && f.theta.windows(2).all(|p| p[0] > p[1]));
        close(f.nu, 0.6, 0.02);
    }
}
