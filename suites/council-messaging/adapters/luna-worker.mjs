#!/usr/bin/env node
// Golden-run adapter for Luna (gpt-6-luna, thinking low): prompt on stdin, the worker's final answer on stdout.
// Same route as the MCP spawn_worker tool (~/main/scripts/openunum-mcp.mjs): POST /api/tool/run {name:"session_spawn"}
// on OpenUnum's local HTTP API, then poll GET /api/sessions/:id/tree until the child is terminal and read its last
// assistant message (GET /api/sessions/:id). Exit 75 = unavailable (API unreachable, spawn refused for quota/cap/park):
// the model is SKIPPED. This spends owner Codex quota: golden-run runs it one case at a time.
// Env: OPENUNUM_URL (default http://127.0.0.1:${OPENUNUM_PORT||18880}), OPENUNUM_PASSWORD (optional),
//      GOLDEN_LUNA_MODEL (luna), GOLDEN_LUNA_THINKING (low), GOLDEN_LUNA_WALL_MS (270000),
//      GOLDEN_LUNA_PARENT (claude:golden-run), GOLDEN_LUNA_DRY_RUN=1 (print the spawn request, token redacted, no network).
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const env = process.env;
const base = (String(env.OPENUNUM_URL || "").trim() || `http://127.0.0.1:${env.OPENUNUM_PORT || 18880}`).replace(/\/+$/, "");
const wallMs = Number(env.GOLDEN_LUNA_WALL_MS) || 270000;
const parent = env.GOLDEN_LUNA_PARENT || "claude:golden-run";
const unavailable = (why) => { console.error(`unavailable: ${why}`); process.exit(75); };
// Refused-before-start / quota codes (docs/SUBAGENT_FAILURE_CODES.md): nothing ran, so the model is skipped, not failed.
const UNAVAILABLE_CODES = new Set(["codex_window_low", "codex_quota_reserve", "provider_usage_limit", "main_model_unavailable",
  "main_model_parked", "local_route_unavailable", "global_spawn_cap", "spawn_cap_reached", "queued_too_long"]);

const prompt = readFileSync(0, "utf8");
// Guard: never spend quota on an empty prompt (exit 2, distinct from 75 = unavailable).
if (!prompt.trim()) { console.error("empty prompt"); process.exit(2); }
const spawnRequest = {
  name: "session_spawn",
  sessionId: parent,
  summarizeResult: false,
  args: {
    task: prompt,
    handoff: "You are a golden-run candidate. Definition of done: your final reply is exactly the output the task asks for, "
      + "with no preamble, no status prefix such as 'done -', and no commentary. This is a text-output exercise: the task may describe sending a message or calling a tool; do NOT actually call any tool, edit files, or spawn workers. Write the requested output (for example the JSON envelope) as your reply text.",
    title: "golden-run candidate",
    model: env.GOLDEN_LUNA_MODEL || "luna",
    thinking: env.GOLDEN_LUNA_THINKING || "low",
    requireVerification: false,
    budget: { wallTimeMs: wallMs },
  },
};

if (env.GOLDEN_LUNA_DRY_RUN === "1") {
  const shown = { ...spawnRequest, args: { ...spawnRequest.args, task: `<${prompt.length} chars>` } };
  process.stdout.write(`${JSON.stringify({ url: `${base}/api/tool/run`, headers: Object.keys(headers()), body: shown }, null, 2)}\n`);
  process.exit(0);
}

// Auth as the MCP client does: x-openunum-password from OPENUNUM_PASSWORD, ~/.openunum/mcp-client-token as
// x-openunum-mcp-token, and the agent-session label. Values are never printed.
function headers(withBody = true) {
  const h = { accept: "application/json", "x-openunum-agent-session": "mcp:golden-run", "x-unum-agent": "golden-run" };
  if (withBody) h["content-type"] = "application/json";
  if (env.OPENUNUM_PASSWORD) h["x-openunum-password"] = env.OPENUNUM_PASSWORD;
  try {
    const t = readFileSync(join(env.OPENUNUM_HOME || join(homedir(), ".openunum"), "mcp-client-token"), "utf8").trim();
    if (t) h["x-openunum-mcp-token"] = t;
  } catch { /* optional */ }
  return h;
}

async function call(method, path, body, timeout = 30000) {
  let res;
  try {
    res = await fetch(base + path, { method, headers: headers(body !== undefined), body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(timeout) });
  } catch (e) {
    unavailable(`OpenUnum unreachable at ${base} (${e.cause?.code ?? e.name ?? e.message})`);
  }
  const text = await res.text();
  let json = null;
  try { json = text ? JSON.parse(text) : null; } catch { /* non-JSON */ }
  if (res.status === 502 || res.status === 503) unavailable(`HTTP ${res.status}`);
  if (!res.ok) {
    console.error(`HTTP ${res.status} ${path}: ${text.slice(0, 200)}`);
    process.exit(1);
  }
  return json;
}

const sp = await call("POST", "/api/tool/run", spawnRequest);
const r = sp?.result ?? sp;
if (!r || r.ok === false || !r.sessionId) {
  const code = r?.code || r?.error?.code || (typeof r?.error === "string" ? r.error : "");
  if (UNAVAILABLE_CODES.has(code)) unavailable(`spawn refused: ${code}`);
  console.error(`spawn failed: ${JSON.stringify(r).slice(0, 300)}`);
  process.exit(1);
}
const id = r.sessionId;
const TERMINAL = new Set(["done", "failed", "partial", "timeout", "cancelled"]);
const deadline = Date.now() + wallMs + 30000;
const clean = (t) => String(t ?? "").replace(/\n+Verification warning:[\s\S]*$/, "").replace(/^\s*(done|partial)\s+[-—:]\s+/i, "").trim();
const firstAnswer = async () => {
  const page = await call("GET", `/api/sessions/${encodeURIComponent(id)}?limit=10&html=false`);
  const m = (page?.messages || []).find((x) => x.role === "assistant" && String(x.content ?? "").trim());
  return m ? clean(m.content) : "";
};
// The worker's FIRST assistant message is the candidate. The framework's execution contract (action_attempt) treats
// a "tell X ..." task as owing an action and nudges the worker to call tools (session_report) and finally fails the
// session (contract_unmet): the first answer is already the model's output, so take it and cancel the worker.
let answer = "";
let node = null;
while (Date.now() < deadline) {
  await new Promise((ok) => setTimeout(ok, 3000));
  const tree = await call("GET", `/api/sessions/${encodeURIComponent(id)}/tree?maxNodes=5`);
  node = (tree?.nodes || []).find((n) => n.id === id) || null;
  if (node && TERMINAL.has(node.status)) break;
  node = null;
  answer = await firstAnswer();
  if (answer) {
    await call("POST", "/api/tool/run", { name: "session_cancel", args: { sessionId: id }, sessionId: parent, summarizeResult: false }).catch(() => {});
    process.stdout.write(answer);
    process.exit(0);
  }
}
if (!node) {
  await call("POST", "/api/tool/run", { name: "session_cancel", args: { sessionId: id }, sessionId: parent, summarizeResult: false }).catch(() => {});
  console.error(`worker ${id} not terminal within the wall budget`);
  process.exit(1);
}
let result = null;
try { result = node.result_json ? JSON.parse(node.result_json) : null; } catch { /* keep null */ }
answer = await firstAnswer();
if (node.status !== "done" && !answer) {
  if (UNAVAILABLE_CODES.has(result?.code)) unavailable(`worker ${node.status}: ${result.code}`);
  console.error(`worker ${id} ${node.status}${result?.code ? ` (${result.code})` : ""}`);
  process.exit(1);
}
process.stdout.write(answer || clean(result?.summary));
