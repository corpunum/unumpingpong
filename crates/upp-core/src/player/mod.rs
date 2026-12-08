// SPDX-License-Identifier: Apache-2.0
//! Players: every coding/agent tool behind one trait. Each player is built once
//! per table and keeps its session across rallies where the tool supports it.

mod cli;
mod openai;
mod openunum;
mod shell;

use crate::config::PlayerSpec;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use cli::{parse_claude, parse_codex, parse_gemini, parse_opencode, Flavor};
pub use openai::strip_think;

/// Called by a player the moment its tool reports a session id, before the call ends
/// (the id otherwise only arrives in the final `Reply`). Idempotent on the caller side.
#[derive(Clone)]
pub struct SessionHook(pub Arc<dyn Fn(&str) + Send + Sync>);

impl std::fmt::Debug for SessionHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionHook")
    }
}

/// Per-call context.
#[derive(Clone, Debug)]
pub struct PlayCtx {
    pub table_id: String,
    pub rally: u32,
    pub cwd: PathBuf,
    /// The table's lease deadline: no call may run past it.
    pub deadline: Instant,
    /// Stable per table (and role): a session id for tools that take one from the caller.
    pub session_key: String,
    /// Environment for process players: `UPP_TABLE`, `UPP_RALLY`, `UPP_DB`, `UPP_RUN`,
    /// `UPP_DEPTH` (so a player can open sub-tables with its table as the parent).
    pub env: BTreeMap<String, String>,
    /// Reasoning effort hint for this rally (the table's `effort`).
    pub effort: Option<String>,
    /// Extra directories to observe for the worker's writes (the table's `observe`).
    pub observe: Vec<String>,
    /// Set when the table is stopped: players abort the running call (process group killed).
    pub cancel: Arc<AtomicBool>,
    /// Early session id report (see `SessionHook`); players that know their session id before
    /// the call ends call `ctx.report_session`.
    pub on_session: Option<SessionHook>,
}

impl PlayCtx {
    pub fn new(
        table_id: &str,
        rally: u32,
        cwd: PathBuf,
        deadline: Instant,
        session_key: &str,
    ) -> PlayCtx {
        PlayCtx {
            table_id: table_id.to_string(),
            rally,
            cwd,
            deadline,
            session_key: session_key.to_string(),
            env: BTreeMap::new(),
            effort: None,
            observe: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            on_session: None,
        }
    }

    /// Tell the runner the tool's session id now (no-op without a hook).
    pub fn report_session(&self, session: &str) {
        if let Some(h) = &self.on_session {
            (h.0)(session);
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// `env` merged under the player's own environment (the player's entries win).
    pub fn env_with(&self, own: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut e = self.env.clone();
        e.insert("UPP_TABLE".into(), self.table_id.clone());
        e.insert("UPP_RALLY".into(), self.rally.to_string());
        e.extend(own.iter().map(|(k, v)| (k.clone(), v.clone())));
        e
    }

    /// Time left for one call: the lease remainder, capped by the player's own timeout.
    pub fn budget(&self, cap_secs: Option<u64>, default_secs: u64) -> Duration {
        self.deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(cap_secs.unwrap_or(default_secs)))
            .max(Duration::from_millis(200))
    }
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    /// Fresh (uncached) input tokens, cache writes included.
    pub tokens_in: u64,
    /// Input tokens read from the provider's prompt cache (billed at a discount).
    pub tokens_cached: u64,
    pub tokens_out: u64,
    /// Cost the tool reported for this call (0 when it reports none).
    pub cost_usd: f64,
    /// The tool's own session/thread id, when it reports one.
    pub session: Option<String>,
}

/// Cache reads are billed at about a tenth of fresh input by Anthropic and OpenAI.
pub const CACHED_WEIGHT: f64 = 0.1;

/// Billable tokens: fresh input + output + cache reads at their discount. The token count
/// on tables, cards and leases.
pub fn billable(tokens_in: u64, tokens_cached: u64, tokens_out: u64) -> u64 {
    tokens_in + tokens_out + (tokens_cached as f64 * CACHED_WEIGHT).round() as u64
}

impl Reply {
    pub fn billable(&self) -> u64 {
        billable(self.tokens_in, self.tokens_cached, self.tokens_out)
    }
}

pub trait Player: Send {
    /// Send one ball (or a return message) and get the answer.
    fn play(&mut self, ball: &str, ctx: &PlayCtx) -> Result<Reply, String>;
    /// True when the player remembers earlier rallies, so a return message need not repeat the brief.
    fn keeps_session(&self) -> bool;
    /// How the player talks to its tool (e.g. "persistent (codex app-server)"), for the
    /// table's events; empty when there is only one way.
    fn mode(&self) -> String {
        String::new()
    }
    /// Crash recovery: rebuild the session from the recorded rallies (ball, answer) and the
    /// tool's session id. Returns true when the player now remembers them.
    fn restore(&mut self, _history: &[(String, String)], _session: Option<&str>) -> bool {
        false
    }
}

/// A player session shared by several tables (`share = "key"`); the lock is held for a
/// table's whole run, so tables with the same key take turns.
pub type SharedPlayer = std::sync::Arc<std::sync::Mutex<Box<dyn Player>>>;

static SHARED: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, SharedPlayer>>,
> = std::sync::OnceLock::new();

/// The shared session for `key` (scoped by the caller, e.g. run id + share key), built from
/// `spec` by the first table that asks.
pub fn shared(key: &str, spec: &PlayerSpec, ctx: &PlayCtx) -> Result<SharedPlayer, String> {
    let pool = SHARED.get_or_init(Default::default);
    let mut m = pool.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = m.get(key) {
        return Ok(p.clone());
    }
    let p: SharedPlayer = std::sync::Arc::new(std::sync::Mutex::new(build(spec, ctx)?));
    m.insert(key.to_string(), p.clone());
    Ok(p)
}

pub fn build(spec: &PlayerSpec, _ctx: &PlayCtx) -> Result<Box<dyn Player>, String> {
    Ok(match spec {
        PlayerSpec::Shell {
            command,
            timeout_secs,
            env,
        } => Box::new(shell::ShellPlayer::new(
            command.clone(),
            *timeout_secs,
            env.clone(),
        )),
        PlayerSpec::Openai { .. } => Box::new(openai::OpenAiPlayer::new(spec.clone())?),
        PlayerSpec::Openunum { .. } => Box::new(openunum::OpenUnumPlayer::new(spec.clone())),
        PlayerSpec::Claude(a) => Box::new(cli::AgentPlayer::new(Flavor::Claude, a.clone())),
        PlayerSpec::Codex(a) => Box::new(cli::AgentPlayer::new(Flavor::Codex, a.clone())),
        PlayerSpec::Gemini(a) => Box::new(cli::AgentPlayer::new(Flavor::Gemini, a.clone())),
        PlayerSpec::Opencode(a) => Box::new(cli::AgentPlayer::new(Flavor::Opencode, a.clone())),
    })
}
