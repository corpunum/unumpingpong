#!/usr/bin/env node
// Unit test of the referee. Run: node test-referee.mjs   (exit 0 = all as expected)
//   fixtures/good/<id>.json            must pass every rule
//   fixtures/bad/<id>.json             must fail
//   fixtures/bad/<id>.<rule>.json      must fail EXACTLY that rule (one mutation each), and every rule has such a file
//   fixtures/good/<id>.<variant>.json  (optional) must pass
import { readFileSync, readdirSync, writeFileSync, mkdtempSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { RULES } from "./referee-showcase.mjs";
const here = dirname(fileURLToPath(import.meta.url));
const suite = JSON.parse(readFileSync(join(here, "suite.json"), "utf8"));
const tmp = mkdtempSync(join(tmpdir(), "showcase-referee-"));
let wrong = 0;
const check = (ok, line) => { if (!ok) wrong++; console.log(`${ok ? "ok  " : "WRONG"} ${line}`); };
const run = (text) => {
  const f = join(tmp, "cand.json"), c = join(tmp, "case.json");
  writeFileSync(f, text); writeFileSync(c, "{}");
  const r = spawnSync("node", [join(here, "referee-showcase.mjs"), f, c], { encoding: "utf8" });
  let v = {}; try { v = JSON.parse(r.stdout); } catch { /* keep {} */ }
  return { status: r.status, v, failed: Object.entries(v.rules ?? {}).filter(([, x]) => !x.pass).map(([k]) => k) };
};
for (const c of suite.cases) {
  const g = run(readFileSync(join(here, "fixtures/good", `${c.id}.json`), "utf8"));
  check(g.status === 0 && g.failed.length === 0 && Object.keys(g.v.rules).length === RULES.length, `good ${c.id} (${RULES.length} rules pass)`);
  const b = run(readFileSync(join(here, "fixtures/bad", `${c.id}.json`), "utf8"));
  check(b.status === 1 && b.failed.length > 0, `bad  ${c.id}  fails ${b.failed.length}: ${b.failed.join(",")}`);
  for (const rule of RULES) {
    const f = join(here, "fixtures/bad", `${c.id}.${rule}.json`);
    let text; try { text = readFileSync(f, "utf8"); } catch { check(false, `bad  missing fixture for rule ${rule}`); continue; }
    const r = run(text);
    check(r.status === 1 && r.failed.length === 1 && r.failed[0] === rule, `bad  ${rule.padEnd(28)} -> ${r.failed.join(",") || "none"}`);
  }
}
for (const f of readdirSync(join(here, "fixtures/good")).filter((n) => /^[^.]+\.[^.]+\.json$/.test(n))) {
  check(run(readFileSync(join(here, "fixtures/good", f), "utf8")).status === 0, `good ${f}`);
}
for (const [name, cand] of [["not json", "hello"], ["code fence", "```json\n{}\n```"], ["array", "[]"], ["empty object", "{}"]]) {
  const r = run(cand);
  check(r.status === 1 && r.failed.length > 0, `neg  ${name}`);
}
process.exit(wrong ? 1 : 0);
