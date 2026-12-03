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

// summary: <= 200 chars, every number/id/hash/path token must be in the context, no invented dates.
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
  const ctxRuns = new Set(ctx.match(/\d+/g) ?? []);
  // A token is known when it appears whole in the context. A hyphenated compound of plain words and
  // numbers ("96-message") is also known when every digit run in it is a digit run of the context;
  // ids such as "M-0043" / "U-1a2b3c4d" are NOT split (single-letter or mixed parts need the whole token).
  const knownToken = (t) => {
    if (known.has(t)) return true;
    const parts = t.split("-");
    if (parts.length < 2) return false;
    if (!parts.every((p) => /^\d+$/.test(p) || /^[A-Za-z]{2,}$/.test(p))) return false;
    return parts.filter((p) => /^\d+$/.test(p)).every((p) => ctxRuns.has(p));
  };
  const toks = [...tokens(s)].filter((t) => /\d/.test(t) || t.includes("/") || /^[0-9a-f]{7,40}$/.test(t));
  const bad = toks.filter((t) => !knownToken(t));
  if (bad.length) reasons.push(`invented facts in summary: ${bad.join(", ")}`);

  // Invented dates/deadlines: a weekday, 'by <when>', today/tomorrow/tonight, clock time, ISO date or
  // 'in N min/hours/days' is flagged unless the same value appears in the context (weekdays compare by day,
  // so "Fri" matches a context "Friday"). Lookarounds keep identifiers (monday_report.rs) from matching.
  const DAYS = { mon: "mon", tue: "tue", wed: "wed", thu: "thu", fri: "fri", sat: "sat", sun: "sun" };
  const NB = String.raw`(?<![\w./:-])`, NA = String.raw`(?![\w/:-]|\.\w)`;
  const dateKeys = (text) => {
    const out = new Map(); // key -> display text
    const add = (k, shown) => out.set(k, out.get(k) ?? shown);
    // full names any case; 3-letter abbreviations only when capitalised (sat/sun/wed/mon are ordinary words)
    for (const m of text.matchAll(new RegExp(`${NB}(monday|tuesday|wednesday|thursday|friday|saturday|sunday|tues|thurs|thur|Mon|Tue|Wed|Thu|Fri|Sat|Sun|MON|TUE|WED|THU|FRI|SAT|SUN)${NA}`, "gi"))) {
      const w = m[1];
      if (w.length === 3 && w !== w[0].toUpperCase() + w.slice(1).toLowerCase() && w !== w.toUpperCase()) continue;
      add(`day:${DAYS[w.slice(0, 3).toLowerCase()]}`, m[0]);
    }
    for (const m of text.matchAll(new RegExp(`${NB}(today|tomorrow|tonight|eod|eob|noon)${NA}`, "gi"))) add(`word:${m[1].toLowerCase()}`, m[0]);
    for (const m of text.matchAll(new RegExp(`${NB}(\\d{1,2}):(\\d{2})(?:\\s?([ap]m))?${NA}`, "gi"))) add(`time:${+m[1]}:${m[2]}${(m[3] ?? "").toLowerCase()}`, m[0]);
    for (const m of text.matchAll(new RegExp(`${NB}(\\d{1,2})\\s?([ap]m)${NA}`, "gi"))) add(`time:${+m[1]}${m[2].toLowerCase()}`, m[0]);
    for (const m of text.matchAll(new RegExp(`${NB}\\d{4}-\\d{2}-\\d{2}${NA}`, "g"))) add(`iso:${m[0]}`, m[0]);
    for (const m of text.matchAll(/\bin\s+(\d+|an?|one|two|three|four|five|six|ten|a\s+couple\s+of|a\s+few)\s*(min(?:ute)?s?|h(?:ou)?rs?|days?)\b/gi)) {
      add(`in:${m[0].toLowerCase().replace(/\s+/g, " ")}`, m[0]);
    }
    return out;
  };
  const ctxDates = dateKeys(ctx);
  const badDates = [...dateKeys(s)].filter(([k]) => !ctxDates.has(k)).map(([, shown]) => shown);
  if (badDates.length) reasons.push(`invented deadline: ${badDates.join(", ")}`);
}
done(reasons);
