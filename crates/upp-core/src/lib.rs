// SPDX-License-Identifier: Apache-2.0
//! UnumPingPong engine.
//!
//! A **table** is a loop with a goal: a *player* (any coding/agent tool) gets a
//! *ball* (a brief), answers, an external *referee* checks the answer with
//! deterministic evidence (commands, files, HTTP, JSON), and the *server*
//! returns the ball with the referee output and a note, or scores the *point*.
//! Many tables run in parallel under a cap; tables chain in series (`after`).
//! Every rally is appended to a SQLite store: a replayable trace.

pub mod adaptive_item_selection;
pub mod api;
pub mod automerge;
pub mod bandit_curriculum_arena;
pub mod bradley_terry_elo;
pub mod bt_tournament_engine;
pub mod card;
#[cfg(unix)]
pub mod commit_check;
pub mod compat;
pub mod config;
pub mod egta_alpharank;
pub mod git;
pub mod glicko2_rating;
pub mod golden;
pub mod matchmaking_math;
pub mod meta_rating_scheduler;
pub mod multi_objective_bandit;
pub mod notify;
pub mod orchestrator;
pub mod player;
pub mod probe;
pub mod proc;
pub mod referee;
pub mod rubric_adjudication_consensus;
pub mod runner;
pub mod scheduler;
pub mod search;
pub mod stats_math;
pub mod store;
pub mod tournament_math;
pub mod trueskill_matcher;

pub use config::{
    Check, CheckSpec, Effort, Lease, MatchFile, OrchestratorSpec, Parallel, PlayerSpec, ServerMode,
    ServerSpec, TableSpec,
};
pub use scheduler::Scheduler;
pub use store::{CardRow, RallyRow, Store, TableRow};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
