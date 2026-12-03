#!/usr/bin/env node
// Deterministic referee for the council-messaging golden suite. No dependencies.
// Usage: node referee-messaging.mjs candidate.json case.json
//   exit 0 = pass, 1 = fail, 2 = referee could not run. stdout = JSON verdict.
// case.json: {id, context, expect:{tool|tools, to, re, kinds, ref}}
//   kinds default to the unumbeat msg.rs KINDS: report|ask|decision|alert|ack.
//   Ack cases set tools:[msg_send,msg_reply] and re==ref: msg_reply{re,summary} (re = the received id) and
//   msg_send kind=ack + ref=<id> are both accepted (corpunum-138); msg_reply carries no ref/to.
import { readFileSync } from "node:fs";

const TOOLS = { msg_send: ["to", "kind", "summary", "ref"], msg_reply: ["re", "summary"] };
const DEFAULT_KINDS = ["report", "ask", "decision", "alert", "ack"];
const MAX_SUMMARY = 200;

const done = (reasons, extra = {}) => {
  const pass = reasons.length === 0;
  console.log(JSON.stringify({ pass, reasons, ...extra }));
  process.exit(pass ? 0 : 1);
};

let cand, kase;
try {
  const [candPath, casePath] = process.argv.slice(2);
  kase = JSON.parse(readFileSync(casePath, "utf8"));
  var raw = readFileSync(candPath, "utf8");
} catch (e) {
  console.log(JSON.stringify({ pass: false, reasons: [`referee error: ${e.message}`] }));
  process.exit(2);
}

const reasons = [];
try {
  cand = JSON.parse(raw);
} catch (e) {
  done([`not valid JSON: ${e.message}`], { head: raw.slice(0, 120) });
}
if (cand === null || typeof cand !== "object" || Array.isArray(cand)) {
  done(["candidate is not a JSON object"]);
}
const ctx = String(kase.context ?? "");
const exp = kase.expect ?? {};
const tools = exp.tools ?? (exp.tool ? [exp.tool] : Object.keys(TOOLS));

if (!Object.hasOwn(TOOLS, cand.tool)) {
  done([`tool ${JSON.stringify(cand.tool)} not in {${Object.keys(TOOLS).join(",")}}`]);
}
if (!tools.includes(cand.tool)) reasons.push(`tool ${cand.tool} but this case expects ${tools.join("|")}`);
const args = cand.args;
if (args === null || typeof args !== "object" || Array.isArray(args)) {
  done([...reasons, "args missing or not an object"]);
}
for (const k of Object.keys(args)) {
  if (!TOOLS[cand.tool].includes(k)) reasons.push(`unknown arg ${JSON.stringify(k)} for ${cand.tool}`);
}
for (const k of Object.keys(cand)) {
  if (k !== "tool" && k !== "args") reasons.push(`unknown top-level key ${JSON.stringify(k)}`);
}

if (cand.tool === "msg_send") {
  if (typeof args.to !== "string" || !args.to) reasons.push("to missing");
  else if (exp.to !== undefined && args.to !== exp.to) reasons.push(`to ${JSON.stringify(args.to)} != expected ${JSON.stringify(exp.to)}`);
  const kinds = exp.kinds ?? DEFAULT_KINDS;
  if (!kinds.includes(args.kind)) reasons.push(`kind ${JSON.stringify(args.kind)} not in {${kinds.join(",")}}`);
}
if (cand.tool === "msg_reply") {
  if (typeof args.re !== "string" || !args.re) reasons.push("re missing");
  else if (exp.re !== undefined && args.re !== exp.re) reasons.push(`re ${JSON.stringify(args.re)} != expected ${JSON.stringify(exp.re)}`);
}

// ref: copied verbatim from the context, never invented.
if (args.ref !== undefined && args.ref !== null && args.ref !== "") {
  if (typeof args.ref !== "string") reasons.push("ref is not a string");
  else if (!ctx.includes(args.ref)) reasons.push(`ref ${JSON.stringify(args.ref)} does not appear in the context (invented)`);
  else if (exp.ref !== undefined && args.ref !== exp.ref) reasons.push(`ref ${JSON.stringify(args.ref)} != expected ${JSON.stringify(exp.ref)}`);
} else if (cand.tool === "msg_send" && exp.ref !== undefined) {
  reasons.push(`ref missing (expected ${JSON.stringify(exp.ref)})`);
}

// summary: <= 200 chars, every number/id/hash/path token must be in the context.
const s = args.summary;
if (typeof s !== "string" || !s.trim()) reasons.push("summary missing");
else {
  if ([...s].length > MAX_SUMMARY) reasons.push(`summary is ${[...s].length} chars (max ${MAX_SUMMARY})`);
  // Tokens are compared whole: "2" is not found inside "2210".
  const tokens = (text) => {
    const out = new Set();
    for (const m of text.matchAll(/[A-Za-z0-9_.\/:~@%+-]+/g)) {
      const t = m[0].replace(/^[.:,;~+%-]+|[.:,;]+$/g, "");
      if (t) out.add(t);
    }
    return out;
  };
  const known = tokens(ctx);
  const toks = [...tokens(s)].filter((t) => /\d/.test(t) || t.includes("/") || /^[0-9a-f]{7,40}$/.test(t));
  const bad = toks.filter((t) => !known.has(t));
  if (bad.length) reasons.push(`invented facts in summary: ${bad.join(", ")}`);
}
done(reasons);
