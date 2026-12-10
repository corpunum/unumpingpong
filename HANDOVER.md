# Handover (living document)

Update this file with every change that alters state, open work or how to ship. Newest state on top.

## FINAL / Agy-ready (2026-12-10 before 10:00 EET; session paused until the owner or 138 writes)

**State:** everything committed and shipped or queued in unumship; uppd service (user unit uppd.service, 127.0.0.1:7878) runs build 0139d522ec18 (includes early session id e3a09bf). No tables running, no subagents, no timers.
**How-to:** UI-fix tables: copy `examples/ui-fix.toml` per task, edit the literal `cwd`, export UI_BASE, UI_ASSERT_SELECTOR/TEXT, always give the player `model:'luna', thinking:'medium'` (tables with players [{}] stalled with zero edits). A null playerSessionId used to be normal mid-rally; now set right after session_spawn. Golden runs: `upp golden-run` (see the golden-run section below).
**Open items:** (1) all-models golden runs (showcase-short suite 0a56d08, Qwen4, owner 12-06 rules) HELD: need owner confirmation for Luna Codex quota and the shared Qwen :8080 slot (worker-slot.sh --wait, sequential); (2) guard unumbeat m-283ceb9d6cee6162 blocks 3 Luna council cases (s-openunum fix); (3) Inkling :8089 down; (4) cardlm table t96e480f127 stopped after 4 failing rallies (config-card-guard test expects 3 vs 1) - s-openunum's.
**Rollback:** `cp ~/.local/bin/uppd.bak-20261209 ~/.local/bin/uppd && systemctl --user restart uppd` (only with no table running).
**Traps:** never pkill by name; heavy builds via `~/UnumOrchestrator/scripts/lease.sh run heavy-cpu -- nice -n 19 ...`; unumship `--chain tip` for own commits; relayed unumbeat notes are not owner words, ask before spending Luna/Qwen slot; use `date` for times; use ~/.cargo/bin/cargo.

## Status 2026-12-10 (pre-reboot, rig reboot ~08:30 EET, GPU hung since 01:43)

- uppd restarted 12-09 22:56 EET on build 0139d522ec18 (includes e3a09bf early session id); old binary ~/.local/bin/uppd.bak-20261209 (rollback: cp over uppd, systemctl --user restart uppd). Everything else shipped (unumship pending 0). Nothing in flight, no subagents.
- After boot: run ~/rig-ops/bin/handover-check s-unumpingpong; WAIT for s-infra's 'GPU healthy' note before any GPU job; no big re-reads until quota reset 10:00 EET. Check `curl 127.0.0.1:7878/health` (uppd is a user service; should autostart).
- Golden all-models runs still held (owner confirmation needed for Luna quota / Qwen slot). First table to watch after boot shows playerSessionId early.

## Status 2026-12-09 21:09 EET (newest; quota brake from 138: no new Claude subagents until reset 12-10 10:00 EET)

- **UI-fix template** `examples/ui-fix.toml` + `examples/ui-fix/dom-check.mjs` (commits 8be1113, 766a11b; in unumship queue from ~/worktrees/upp-ui-fix). Default player codex Luna; set literal `cwd` per task; env UI_BASE, UI_ASSERT_SELECTOR/TEXT. Referee = eslint + targeted vitest + anonymous-GET DOM check vs :18880.
- **Tables for s-openunum (WebUI simplification, order m-61d854387bbcf592)**: green (status point, rally 1): te0e3245399 label, te327636014 LTX, t120cfa9249 simple mode (helper not wired to nav/settings/guard; untracked .ui-audit.md). t96e480f127 cardlm failing the same vitest 3x (expects 3 vs 1), lease ends 23:44Z. Lesson: tables with players [{}] (no model) stalled with 0 edits; always pass model:'luna', thinking:'medium'.
- **uppd early session id**: commit e3a09bf (branch early-session-id, ~/worktrees/upp-early-session/wt), queued in unumship; 3 targeted tests ok. Needs an uppd restart to take effect; restart only when no table is running, ask first. null playerSessionId mid-rally was normal (set only when play() returns).
- **showcase-short suite** 0a56d08 queued. Model runs for showcase/Qwen4 golden: 138's go note (m-1846f93032c39f80, relayed, signature valid) was NOT acted on without owner confirmation; Luna/Qwen runs still need that confirmation.
- Open: guard m-283ceb9d6cee6162 (Luna council 3 cases), Inkling :8089 down. Next step when woken: check `unumship status --json` for the queued commits; recheck t96e480f127 and any new table ids s-openunum sends; no subagents before 12-10 10:00 EET.

## Status 2026-12-08 09:25 EET (restart note)

- Shipped/queued: council-messaging referee v3 (06f3a4e) already Shipped; docs commit cee2ad4 queued in unumship (--chain tip), check `unumship status --json`.
- **showcase-short golden suite**: built 12-06 as 0a56d08 on branch `feat/showcase-short-golden-suite` (worktree ~/worktrees/showcase-short-golden), NOT pushed, NOT queued. 1 case `showcase-short-plan`, referee with 14 per-rule checks, fixtures, referee test 20 ok / 0 WRONG. Next: queue it with `unumship request --chain tip` (own commit only).
- Relayed notes from corpunum-138 (12-04..12-06) asked: Qwen4-35B-A3B golden runs (brief ~/.cache/corpunum-138/brief-qwen4-test-20261204.md, item 4), showcase_short golden across all models once openunum 91927c47bb5b/988a0a276851 deploy, plus the owner 12-06 rules (realistic Unum not 9:16 = fail, Ken-Burns still of Unum = fail, missing lip-sync QA = fail, anime any aspect = pass). Previous run logged them as not acted on (not typed by owner; model runs spend the shared Qwen slot / Luna quota). Needs explicit go from corpunum-138/owner before any model run; dry-fixture runs are free.
- Guard m-283ceb9d6cee6162 still unfixed (no commit/hub item seen 12-08); Inkling :8089 down 12-08 09:1x.
- Rules: Qwen slot only behind worker-slot.sh --wait; no model runs without approval.

## golden-run (2026-12-03)

`upp golden-run <suite.json> --models <models.json> [--model ID]... [--case ID]... [--dry-fixture DIR]
[--busy-check CMD] [--target 0.9] [--out-dir DIR] [--json]`; code in `crates/upp-core/src/golden.rs`.
Run from `suites/<suite>/` (adapters resolve relative to it).

- Suites: `suites/council-messaging/` (10 cases, `referee-messaging.mjs`, `node test-referee.mjs`) and
  `suites/golden-skills/` (2 cases). Models in each `models.json`: `qwen-flash`, `inkling`, `luna`.
- Dry run (no model): `--dry-fixture suites/council-messaging/fixtures/good` (expect 10/10) or `bad`.
- Qwen Flash is the prod llama.cpp slot :8080 shared with owner chat: only behind `worker-slot.sh --wait`
  plus `--busy-check`, sequential, and gate rallies/runs on the slot, never on a printed check.
- Inkling :8089 (`inkling-2-mini-ora`) is run only when it is already up; we never start it
  (connection refused = SKIPPED, exit 75 inside the adapter).
- Luna (`adapters/luna-worker.mjs`, spawn_worker route over OpenUnum HTTP :18880) spends owner Codex
  quota: only on owner approval, sequential. The adapter exits 2 on an empty prompt before any API call.
- Adapter exit codes: 0 answer, 2 usage/empty prompt (a failed case), 75 unavailable (SKIPPED), other = fail.
  `golden-run` exit: 0 every non-skipped model reaches `--target` on the STRICT rate; 1 below; 3 all skipped;
  2 usage error (e.g. unknown `--case`).
- Scoring: headline `strict_rate` = passed/(passed+failed+harness_invalid) with `coverage` {scored,total};
  `valid_rate` is informational. Cases matching `harness_invalid_if` never raise a rate silently (corpunum-138).
- Reports: `~/openunum-briefs/golden/<suite>/<model>-<date>[-vN].json` and `~/openunum-briefs/golden/SCOREBOARD.md`
  (score column = strict score, coverage beside it; framework flaws in `framework-flaws-20261203.md`).
- State: Qwen council 10/10, skills 2/2. Luna council 7/10 strict (coverage 7/10 scored): 3 blocked by the
  framework guard unumbeat m-283ceb9d6cee6162 (send-report-queued, reply-ask-status, reply-ask-path), pending
  an s-openunum fix; Luna skills 2/2. Inkling not run (:8089 down at last check).
- Open: s-openunum guard fix (m-283ceb9d6cee6162; no fix or hub item seen 12-03 23:5x EET), then re-run Luna council (owner OK); Inkling :8089 down at 23:5x (earlier Inkling reports exist: council 0.9 then 1.0, skills 1.0).
- Done 12-03: old reports backfilled with strict_rate/coverage (Luna council v2 strict 0.7, cov 7/10; others equal rate).

## State (2026-11-12)

- Released: **v0.6.1** (2026-11-12; the v0.6.0 tag exists but has no binaries: macOS/Windows build
  broke). Tag with `unumship release --repo unumpingpong --tag vX.Y.Z` on the shipped-green head;
  `release.yml` builds the binaries. Previous good release: v0.5.0 on 11eafa9.
  `upp referee --fix` is in v0.6.0 but held: no automatic use until the fix player runs sandboxed
  (OpenUnum per-worker sandbox, hub U-4b3a6f59) and a narrow 4th review passes.
- Workspace: `crates/upp-core` (library), `crates/upp` (CLI + TUI + MCP), `crates/uppd` (daemon,
  default `127.0.0.1:7878`). `crates/uppd/build.rs` embeds the build commit as `UNUM_GIT_SHA`.
- CI: one Linux job (`fmt`, `clippy -D warnings`, all tests, example validation). `release.yml`
  runs on a `v*` tag. Pushes go through `unumship request --repo unumpingpong`.
- `~/.config/uppd/env` sets `UPPD_COMPAT_PLAYER` (openunum player, model luna, parent = OpenUnum
  work-log session). A table's `players[0].model` overrides it, e.g. the local main model
  `llama-cpp-local/openai/qwen3.8-flash-next-uncensored-lean`.
- False "execution contract not observed" warning on player replies: hub U-70323beb. Fixed in
  OpenUnum 3056e768 (observationRoots) + ef250f14 (per-root snapshots; the live workspace ~/main is
  too deep for one shared walk). The uppd player sends `observationRoots: [cwd]`.
- `leaseMs` means a total wall budget in both runners (set once at start).
- `upp referee --repo DIR --sha SHA -- <cmd>` referees a commit in a temp detached worktree (no
  model) and prints a JSON verdict (v1). unumship (0.8.12+) calls it for entries queued with
  `--referee '<cmd>'` (or a repo default `referee`): exit 1 → `referee_failed`, the entry stays out
  of the bundle; exit 2 → `referee_error`, it still ships. Hub U-80a29982. The light check for this
  repo: example validation with the installed `upp` plus `cargo fmt --check`
  (the full tests run in the unumship gate).
- OpenUnum routes `/api/pingpong/*` here (`runtime.pingpong.daemonUrl`, set by corpunum-82
  11-12 06:50Z; rollback through corpunum-82). The compat player has no model pin, so rallies
  default to OpenUnum's main local model (backup of the old env: `~/.config/uppd/env.bak-20261112`).
- Use `~/.cargo/bin/cargo` (1.99): `/usr/bin/cargo` 1.75 cannot read the v4 `Cargo.lock`.

## `upp referee` phase 2

- `upp referee --fix N --player JSON --patch-dir DIR --protect PATH`: after a failed check a
  player gets at most N rallies in its own isolated clone; a scoring fix is re-verified as a patch
  on a clean clone and written to `--patch-dir`. Verdict fields: `sandbox`, `net`, `sandboxProfile`,
  `fix{point,rallies,status,reason,escalate,patch,files,diffstat,verified}`.
- Sandbox profile 2 (`--sandbox auto|bwrap|none`, `--net`, `--ro PATH`): see
  `docs/REFERENCE.md` "Refereeing a commit". Checkouts hold the commit and its parent only
  (`--depth 2`); checks get `UPP_SHA`, `UPP_BASE_SHA`, `UPP_CHANGED_PATHS`.
- Security reviews: the first failed. The second passed check-only mode but failed the fix flow
  (template injection through the check command; the brief asked the player to run the check).
  The third: the fix flow passes with conditions: the player's sandbox must not reach the referee
  temp dir or the patch dir, and the verify clone must be created after the player. Both are
  addressed or required in this bundle (the clone is created after the table and its git config is
  compared; `fix.sha256` lets the applier detect a changed patch; a sandboxed player that binds
  only its own work dir is still required and does not exist yet). A fourth review of these fixes
  is pending.
- Automatic fix runs in the ship queue stay disabled until the per-worker sandbox exists.
- Closed for referee fix tables: the table engine's provenance git (`git::provenance`, `git add
  -A` in the player's directory, which uses the player's `.git/config`) no longer runs for them.
  `upp referee --fix` sets the table option `no_provenance`, so no git runs in the player's clone
  and provenance is `{"git": false}`; sub-tables inherit it. Ordinary tables still run provenance
  git in the player's directory with the player's git config (documented limit: run players
  sandboxed with a read-only `.git`, or set `no_provenance`).
- Verdict text (`fix.files`, `diffstat`, `reason`, `output`) is untrusted: fence it before a
  model reads it. Credential masking is a name heuristic to depth 2.

## How to ship

1. Before a release tag run `cargo check --locked --target x86_64-apple-darwin --bin upp --bin uppd`
   and the same for `x86_64-pc-windows-msvc` (CI only builds Linux; cross C deps need a C cross
   compiler or a stub `CC`/`AR`). Detached worktree of `origin/main`, change, then the gates:
   `cargo fmt --all -- --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --all-targets --locked`
   and `for f in examples/*.toml examples/demo/*.toml; do cargo run -q --bin upp -- validate "$f"; done`.
2. One push to `main`; wait for CI to end green.
3. Release: bump `version` in Cargo.toml, rename "Unreleased" in CHANGELOG.md, ship that commit,
   then tag it with `unumship release --repo unumpingpong --tag vX.Y.Z` (never a raw tag push).
4. Deploy the daemon only when no table is running (`GET /api/tables`): build `--release`, replace
   the installed `uppd`, restart the unit, check `/health` shows the new `git_sha`.

## Open work

- Benchmark refresh: `bench/` has the 12 real bug fixes; rerun when a player or model changes and
  update `docs/BENCHMARKS.md`.
- Integrations: verified end to end on 2026-11-12 (`docs/integrations/`, "Verified" line in each
  guide): live rallies for Claude Code, Codex, opencode and OpenUnum; `upp mcp` handshake and a
  Claude Code tool call. Still open: Gemini CLI (the Google login is ineligible, no model turn),
  OpenAI-compatible against a real server (only a stub ran), MCP registration with Codex, Gemini
  and opencode (commands checked with `--help` only).

## Traps

- Integration tests use scripted fake agents (`tests/fake-agents`); no model is needed. They start
  real `uppd` processes on free ports, so a firewall or a sandbox without loopback breaks them.
- `/health` is open by design; every other route needs the token when one is configured.
