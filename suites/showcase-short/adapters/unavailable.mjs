#!/usr/bin/env node
// Stub adapter for a model that has no automated route yet. Reads (and discards) the prompt, prints why on
// stderr and exits 75, which golden-run records as SKIPPED (never as a fail). It makes NO network or API call.
// Env: GOLDEN_STUB_NAME (label), GOLDEN_STUB_TODO (what is missing).
import { readFileSync } from "node:fs";
try { readFileSync(0); } catch { /* stdin may be closed */ }
const name = process.env.GOLDEN_STUB_NAME || process.env.GOLDEN_MODEL_ID || "model";
console.error(`unavailable: no automated adapter for ${name} yet. TODO: ${process.env.GOLDEN_STUB_TODO || "write an adapter (prompt on stdin, candidate on stdout)"}`);
process.exit(75);
