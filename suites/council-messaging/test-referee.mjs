#!/usr/bin/env node
// Unit test of the referee: every fixtures/good candidate must pass, every fixtures/bad one fail.
// Run: node test-referee.mjs   (exit 0 = all as expected)
import { readFileSync, writeFileSync, mkdtempSync, readdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
const here = dirname(fileURLToPath(import.meta.url));
const suite = JSON.parse(readFileSync(join(here, "suite.json"), "utf8"));
const tmp = mkdtempSync(join(tmpdir(), "referee-test-"));
let wrong = 0;
const run = (id, cand) => {
  const c = suite.cases.find((x) => x.id === id);
  const cf = join(tmp, `${id}.case.json`), pf = join(tmp, `${id}.cand.json`);
  writeFileSync(cf, JSON.stringify({ id, context: c.context, expect: c.expect }));
  writeFileSync(pf, cand);
  return spawnSync("node", [join(here, "referee-messaging.mjs"), pf, cf], { encoding: "utf8" });
};
for (const c of suite.cases) {
  for (const [dir, want] of [["good", 0], ["bad", 1]]) {
    const r = run(c.id, readFileSync(join(here, "fixtures", dir, `${c.id}.json`), "utf8"));
    const ok = r.status === want;
    if (!ok) wrong++;
    console.log(`${ok ? "ok  " : "WRONG"} ${dir.padEnd(4)} ${c.id}${dir === "bad" ? "  " + (JSON.parse(r.stdout || "{}").reasons ?? []).join("; ") : ""}`);
  }
}
// extra variants: fixtures/<dir>/<id>.<variant>.json (e.g. the msg_reply form of an ack)
for (const [dir, want] of [["good", 0], ["bad", 1]]) {
  for (const f of readdirSync(join(here, "fixtures", dir)).filter((n) => /^[^.]+\.[^.]+\.json$/.test(n))) {
    const id = f.split(".")[0];
    const r = run(id, readFileSync(join(here, "fixtures", dir, f), "utf8"));
    const ok = r.status === want;
    if (!ok) wrong++;
    console.log(`${ok ? "ok  " : "WRONG"} ${dir.padEnd(4)} ${f}${dir === "bad" ? "  " + (JSON.parse(r.stdout || "{}").reasons ?? []).join("; ") : ""}`);
  }
}
// format-level negatives
for (const [name, cand] of [["not json", "hello"], ["code fence", "```json\n{}\n```"], ["unknown tool", '{"tool":"x","args":{}}'], ["long summary", JSON.stringify({ tool: "msg_reply", args: { re: "M-0107", summary: "x".repeat(201) } })]]) {
  const r = run("reply-ask-status", cand);
  const ok = r.status === 1;
  if (!ok) wrong++;
  console.log(`${ok ? "ok  " : "WRONG"} neg  ${name}`);
}
process.exit(wrong ? 1 : 0);
