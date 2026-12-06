#!/usr/bin/env node
// Render the model x rule table from golden-run report JSONs (one report-<model>.json per model, or the array
// printed by `golden-run --json`). Reads only; writes one Markdown file.
// Usage: node render-table.mjs <report-dir | report.json>... [--out FILE] [--date YYYY-MM-DD]
//   default --out: ~/openunum-briefs/shorts-recipe-golden-<date>.md   (date = today, local)
import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { RULES } from "./referee-showcase.mjs";

const args = process.argv.slice(2);
const opt = (name) => { const i = args.indexOf(name); return i < 0 ? null : args.splice(i, 2)[1]; };
const out0 = opt("--out");
const date = opt("--date") || new Date().toLocaleDateString("sv-SE");
const out = out0 || join(homedir(), "openunum-briefs", `shorts-recipe-golden-${date}.md`);
if (!args.length) { console.error("usage: render-table.mjs <report-dir|report.json>... [--out FILE] [--date D]"); process.exit(2); }

const reports = [];
for (const a of args) {
  const files = statSync(a).isDirectory() ? readdirSync(a).filter((f) => /^report-.*\.json$/.test(f)).map((f) => join(a, f)) : [a];
  for (const f of files) { const j = JSON.parse(readFileSync(f, "utf8")); reports.push(...(Array.isArray(j) ? j : [j])); }
}
if (!reports.length) { console.error("no report-*.json found"); process.exit(2); }

// One cell per (model, rule): PASS/FAIL from the referee verdict of the case; otherwise the case status.
const cell = (rep, rule) => {
  const r = (rep.results || []).find((x) => x.status !== "skipped") || (rep.results || [])[0];
  if (!r) return "n/a";
  if (r.status === "skipped") return "SKIPPED";
  if (r.status === "harness_invalid") return "INVALID";
  const v = r.evidence?.rules?.[rule] ?? r.evidence?.verdict?.rules?.[rule];
  if (v) return v.pass ? "PASS" : "FAIL";
  return r.status === "pass" ? "PASS" : "FAIL (no rule detail)";
};
const pct = (x) => (x == null ? "n/a" : x.toFixed(2));
const lines = [`# showcase_short golden run, ${date}`, "",
  "Model x rule, from golden-run reports (suite `showcase-short`, dry_run plans, referee `referee-showcase.mjs`).",
  "SKIPPED = adapter unavailable (exit 75), not a fail. INVALID = harness answered, counts against strict.", "",
  `| rule | ${reports.map((r) => r.model).join(" | ")} |`, `|---|${reports.map(() => "---").join("|")}|`];
for (const rule of RULES) lines.push(`| ${rule} | ${reports.map((r) => cell(r, rule)).join(" | ")} |`);
lines.push(`| **strict_rate** | ${reports.map((r) => pct(r.strict_rate)).join(" | ")} |`);
lines.push(`| coverage scored/total | ${reports.map((r) => `${r.coverage?.scored ?? 0}/${r.coverage?.total ?? 0}`).join(" | ")} |`);
lines.push(`| skipped | ${reports.map((r) => r.skipped ?? 0).join(" | ")} |`);
lines.push("", "Failed rules go back to the skill (step 1) until every model passes, or the model is marked not fit for this skill.", "");
const fails = reports.flatMap((r) => (r.results || []).filter((x) => x.status === "fail").flatMap((x) => (x.evidence?.reasons || []).map((m) => `- ${r.model}: ${m}`)));
if (fails.length) lines.push("## Failure reasons", "", ...fails, "");
writeFileSync(out, lines.join("\n"));
console.log(`wrote ${out}`);
