#!/usr/bin/env node
// UI fix referee, check (c): live DOM assertion.
//
// Usage (run with cwd = the worktree, or set UI_WORKTREE):
//   UI_ASSERT_SELECTOR='#projects-page' UI_ASSERT_TEXT='Projects' node dom-check.mjs
//   node dom-check.mjs --self-test
//
// Env: UI_WORKTREE (default cwd), UI_LIVE (default http://127.0.0.1:18880),
//      UI_PAGE (default /index.html), UI_ASSERT_SELECTOR (required), UI_ASSERT_TEXT (optional),
//      UI_SHOT_DIR (default: parent of the worktree), UI_TIMEOUT_MS (default 10000),
//      UI_LIB_FROM (optional extra dir to resolve playwright/jsdom from; explicit, read-only).
//
// WHAT THIS DOES
//   Starts a tiny static server on a spare port (listen(0)) that serves <worktree>/src/ui.
//   Anything not found there, and every /api/* path, is forwarded as a GET to the live server.
//   Only GET/HEAD are accepted; any other method gets 405 here and is never forwarded. The
//   browser additionally aborts every non-GET request and every request to a foreign origin.
//   No cookies, Authorization header, owner token or WebUI owner header is sent or added:
//   the page sees the live API exactly as an anonymous client would.
//   The server's pid goes to a pidfile in the tmp dir (removed on exit; a stale one whose pid is
//   dead is replaced; we only ever signal our own pid, never pkill by name).
//
// WHAT IS VERIFIED
//   - the worktree's HTML/JS/CSS loads and runs in a real browser (playwright chromium) or,
//     as a fallback, in JSDOM;
//   - the selector exists (and contains UI_ASSERT_TEXT) after the page's scripts ran against
//     live GET data;
//   - with a browser lib: a screenshot <UI_SHOT_DIR>/<worktree-name>-dom-check.png is written.
// WHAT IS NOT VERIFIED
//   - anything behind owner auth: anonymous GETs to protected endpoints return 401/403 and the
//     page renders its logged-out/empty state. The count of non-2xx proxied GETs is printed.
//   - any write path (POST/PUT/DELETE buttons): blocked on purpose, so those flows are untested;
//   - websocket/SSE streams (not proxied), service workers, cross-origin assets;
//   - the page is served from a different origin than the live server, so CORS/cookie-bound
//     behaviour differs from production; the live server's own built UI is not what is tested.
//   - JSDOM fallback: no layout, no screenshot, limited fetch/CSS; selector/text only.
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';

const MIME = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.mjs': 'text/javascript',
  '.css': 'text/css', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png',
  '.jpg': 'image/jpeg', '.ico': 'image/x-icon', '.woff2': 'font/woff2', '.txt': 'text/plain' };

function loadLib(name, roots) {
  for (const root of roots.filter(Boolean)) {
    try {
      const req = createRequire(path.join(root, 'noop.js'));
      return { mod: req(name), from: root };
    } catch { /* try next */ }
  }
  return null;
}

function findChromium() {
  for (const p of [process.env.UI_CHROMIUM, '/snap/bin/chromium', '/usr/bin/chromium', '/usr/bin/chromium-browser', '/usr/bin/google-chrome']) {
    if (p && fs.existsSync(p)) return p;
  }
  return undefined;
}

function pidAlive(pid) { try { process.kill(pid, 0); return true; } catch { return false; } }

function writePidfile(port) {
  const file = path.join(os.tmpdir(), `ui-fix-dom-check-${port}.pid`);
  if (fs.existsSync(file)) {
    const old = Number(fs.readFileSync(file, 'utf8').trim());
    if (old && old !== process.pid && pidAlive(old)) throw new Error(`pidfile ${file} belongs to live pid ${old}`);
  }
  fs.writeFileSync(file, String(process.pid));
  return file;
}

export async function startServer({ uiRoot, liveBase }) {
  const stats = { proxied: 0, nonOk: [], blocked: [], methods: [] };
  const live = new URL(liveBase);
  const server = http.createServer((req, res) => {
    stats.methods.push(req.method);
    if (req.method !== 'GET' && req.method !== 'HEAD') {
      stats.blocked.push(`${req.method} ${req.url}`);
      res.writeHead(405, { allow: 'GET, HEAD' }); res.end('read-only harness'); return;
    }
    const u = new URL(req.url, 'http://x');
    const rel = decodeURIComponent(u.pathname);
    const file = path.resolve(uiRoot, '.' + (rel.endsWith('/') ? rel + 'index.html' : rel));
    const inside = file === uiRoot || file.startsWith(uiRoot + path.sep);
    if (!rel.startsWith('/api/') && inside && fs.existsSync(file) && fs.statSync(file).isFile()) {
      res.writeHead(200, { 'content-type': MIME[path.extname(file)] || 'application/octet-stream' });
      req.method === 'HEAD' ? res.end() : fs.createReadStream(file).pipe(res); return;
    }
    // forward as anonymous GET: no cookie, no authorization, no owner headers
    stats.proxied++;
    const up = http.request({ host: live.hostname, port: live.port, path: u.pathname + u.search, method: 'GET',
      headers: { accept: req.headers.accept || '*/*' }, timeout: 8000 }, (r) => {
      if (r.statusCode < 200 || r.statusCode >= 300) stats.nonOk.push(`${r.statusCode} ${u.pathname}`);
      const h = { ...r.headers }; delete h['set-cookie'];
      res.writeHead(r.statusCode, h); r.pipe(res);
    });
    up.on('timeout', () => up.destroy(new Error('live timeout')));
    up.on('error', (e) => { stats.nonOk.push(`ERR ${u.pathname} ${e.message}`); if (!res.headersSent) res.writeHead(502); res.end(); });
    up.end();
  });
  await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
  const port = server.address().port;
  const pidfile = writePidfile(port);
  const stop = () => { try { fs.rmSync(pidfile, { force: true }); } catch {} return new Promise((ok) => server.close(ok)); };
  return { port, stats, stop, pidfile };
}

export async function check(opts) {
  const { worktree, live, page = '/index.html', selector, text, shotDir, timeoutMs = 10000, libFrom } = opts;
  const uiRoot = path.resolve(worktree, 'src/ui');
  if (!fs.existsSync(uiRoot)) throw new Error(`no src/ui in ${worktree}`);
  if (!selector) throw new Error('UI_ASSERT_SELECTOR is required');
  const roots = [worktree, libFrom];
  const srv = await startServer({ uiRoot, liveBase: live });
  const url = `http://127.0.0.1:${srv.port}${page}`;
  const result = { engine: null, url, ok: false, detail: '', shot: null };
  try {
    const pw = loadLib('playwright', roots);
    const jsdom = pw ? null : loadLib('jsdom', roots);
    if (pw) {
      result.engine = `playwright (from ${pw.from})`;
      const browser = await pw.mod.chromium.launch({ headless: true, executablePath: findChromium() });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 } });
        const pg = await ctx.newPage();
        await pg.route('**/*', (route) => {
          const r = route.request();
          const ok = r.method() === 'GET' && (r.url().startsWith(`http://127.0.0.1:${srv.port}/`) || r.url().startsWith('data:'));
          return ok ? route.continue() : route.abort();
        });
        await pg.goto(url, { waitUntil: 'domcontentloaded', timeout: timeoutMs });
        try { await pg.waitForSelector(selector, { timeout: timeoutMs }); } catch { /* reported below */ }
        const loc = pg.locator(selector).first();
        const n = await pg.locator(selector).count();
        let content = n ? (await loc.innerText().catch(() => '')) : '';
        if (n && text) {
          try { await pg.waitForFunction(([s, t]) => (document.querySelector(s)?.innerText || '').includes(t), [selector, text], { timeout: timeoutMs }); } catch {}
          content = await loc.innerText().catch(() => '');
        }
        if (shotDir) {
          fs.mkdirSync(shotDir, { recursive: true });
          result.shot = path.join(shotDir, `${path.basename(path.resolve(worktree))}-dom-check.png`);
          await pg.screenshot({ path: result.shot, fullPage: true });
        }
        result.ok = n > 0 && (!text || content.includes(text));
        result.detail = n === 0 ? `selector not found: ${selector}` : (text && !content.includes(text) ? `text "${text}" not in ${selector} (got ${JSON.stringify(content.slice(0, 120))})` : 'ok');
      } finally { await browser.close(); }
    } else if (jsdom) {
      result.engine = `jsdom (from ${jsdom.from}); no screenshot`;
      const { JSDOM } = jsdom.mod;
      const dom = await JSDOM.fromURL(url, { runScripts: 'dangerously', resources: 'usable', pretendToBeVisual: true });
      const find = () => dom.window.document.querySelector(selector);
      const okNow = () => { const el = find(); return !!el && (!text || (el.textContent || '').includes(text)); };
      const t0 = Date.now();
      while (!okNow() && Date.now() - t0 < timeoutMs) await new Promise((r) => setTimeout(r, 100));
      const el = find();
      result.ok = okNow();
      result.detail = result.ok ? 'ok' : (!el ? `selector not found: ${selector}` : `text "${text}" not in ${selector}`);
      dom.window.close();
    } else {
      throw new Error('no playwright and no jsdom resolvable from the worktree (install one there; never symlink node_modules)');
    }
  } finally { await srv.stop(); }
  result.proxied = srv.stats.proxied;
  result.nonOkProxied = srv.stats.nonOk;
  result.blockedWrites = srv.stats.blocked;
  return result;
}

async function selfTest() {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ui-fix-selftest-'));
  fs.mkdirSync(path.join(tmp, 'src/ui'), { recursive: true });
  fs.copyFileSync(path.join(here, 'fixture/index.html'), path.join(tmp, 'src/ui/index.html'));
  const seen = [];
  const fake = http.createServer((req, res) => {
    seen.push(`${req.method} ${req.url} auth=${!!req.headers.authorization} cookie=${!!req.headers.cookie}`);
    res.writeHead(200, { 'content-type': 'application/json' }); res.end('{"state":"ok"}');
  });
  await new Promise((ok) => fake.listen(0, '127.0.0.1', ok));
  const failures = [];
  try {
    // self-test only: borrow a lib from ~/main read-only if the fixture dir has none
    const libFrom = process.env.UI_LIB_FROM || path.join(os.homedir(), 'main');
    const base = { worktree: tmp, live: `http://127.0.0.1:${fake.address().port}`, shotDir: path.join(tmp, 'shots'), timeoutMs: 8000, libFrom };
    const pos = await check({ ...base, selector: '#status', text: 'live-ok' });
    console.log('positive:', JSON.stringify(pos));
    if (!pos.ok) failures.push('positive case should pass');
    if (pos.engine?.startsWith('playwright') && !(pos.shot && fs.existsSync(pos.shot))) failures.push('screenshot missing');
    const neg = await check({ ...base, selector: '#status', text: 'does-not-exist', timeoutMs: 1500 });
    console.log('negative:', JSON.stringify(neg));
    if (neg.ok) failures.push('negative case should fail');
    const nosel = await check({ ...base, selector: '#nope', timeoutMs: 1500 });
    if (nosel.ok) failures.push('missing selector should fail');
    if (seen.some((s) => !s.startsWith('GET '))) failures.push(`live saw non-GET: ${seen}`);
    if (seen.some((s) => s.includes('auth=true') || s.includes('cookie=true'))) failures.push('credentials forwarded');
    if (!seen.some((s) => s.includes('/api/ping'))) failures.push('live GET /api/ping never seen');
    console.log('live saw:', seen.join(' | '));
  } catch (e) { failures.push(e.message); } finally {
    await new Promise((ok) => fake.close(ok));
    fs.rmSync(tmp, { recursive: true, force: true });
  }
  if (failures.length) { console.error('SELF-TEST FAIL:', failures.join('; ')); return 1; }
  console.log('SELF-TEST OK');
  return 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  if (process.argv.includes('--self-test')) {
    process.exit(await selfTest());
  }
  const worktree = path.resolve(process.env.UI_WORKTREE || process.cwd());
  try {
    const r = await check({
      worktree, live: process.env.UI_LIVE || 'http://127.0.0.1:18880', page: process.env.UI_PAGE || '/index.html',
      selector: process.env.UI_ASSERT_SELECTOR, text: process.env.UI_ASSERT_TEXT,
      shotDir: process.env.UI_SHOT_DIR || path.dirname(worktree),
      timeoutMs: Number(process.env.UI_TIMEOUT_MS || 10000), libFrom: process.env.UI_LIB_FROM,
    });
    console.log(JSON.stringify(r, null, 1));
    process.exit(r.ok ? 0 : 1);
  } catch (e) { console.error('dom-check error:', e.message); process.exit(2); }
}
