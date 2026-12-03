#!/usr/bin/env node
// Golden-run adapter: prompt on stdin, one chat completion against an OpenAI-compatible
// server, candidate text on stdout. Exit 75 = service unavailable (the model is SKIPPED).
// Env: GOLDEN_BASE_URL (e.g. http://127.0.0.1:8080/v1), GOLDEN_API_MODEL, GOLDEN_API_KEY (optional).
import { readFileSync } from "node:fs";
const base = process.env.GOLDEN_BASE_URL;
if (!base) { console.error("GOLDEN_BASE_URL not set"); process.exit(75); }
const prompt = readFileSync(0, "utf8");
const headers = { "content-type": "application/json" };
if (process.env.GOLDEN_API_KEY) headers.authorization = `Bearer ${process.env.GOLDEN_API_KEY}`;
let res;
try {
  res = await fetch(`${base.replace(/\/$/, "")}/chat/completions`, {
    method: "POST",
    headers,
    signal: AbortSignal.timeout(240000),
    body: JSON.stringify({
      model: process.env.GOLDEN_API_MODEL ?? "",
      temperature: 0,
      messages: [{ role: "user", content: prompt }],
    }),
  });
} catch (e) {
  console.error(`unreachable: ${e.cause?.code ?? e.message}`);
  process.exit(75);
}
if (res.status === 502 || res.status === 503) { console.error(`HTTP ${res.status}`); process.exit(75); }
if (!res.ok) { console.error(`HTTP ${res.status}`); process.exit(1); }
const j = await res.json();
process.stdout.write(j.choices?.[0]?.message?.content ?? "");
