#!/usr/bin/env node
/**
 * Playwright E2E tests for the strict-CSP OwO Room local control-plane surface (ui/room/).
 *
 * Serves ui/room/ over ephemeral 127.0.0.1:0 with owo-control's exact STRICT_CSP header
 * and 32-hex X-OwO-Token enforcement, backed by an in-memory mock owo-roomd host API.
 */

import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '..');
const BUNDLE_DIR = path.join(REPO_ROOT, 'ui', 'room');

const STRICT_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

const CONTENT_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.mjs': 'application/javascript; charset=utf-8',
  '.svg': 'image/svg+xml; charset=utf-8',
  '.woff2': 'font/woff2',
  '.json': 'application/json; charset=utf-8',
  '.txt': 'text/plain; charset=utf-8',
};

function loadPlaywright() {
  const require = createRequire(import.meta.url);
  if (process.env.PLAYWRIGHT_MODULE) {
    return require(process.env.PLAYWRIGHT_MODULE);
  }
  return require('playwright');
}

function createMockBackend() {
  const backend = {
    theme: 'owo_brass',
    daemonMode: 'online', // 'online' | 'starting' | 'offline'
    ingressStatus: { available: true, mode: 'funnel', reason: '' },
    room: null,
    peers: [],
    knocks: [],
    terminals: [],
    recording: { speak_available: false, recording: false },
    calls: [],
    reset() {
      this.daemonMode = 'online';
      this.ingressStatus = { available: true, mode: 'funnel', reason: '' };
      this.room = null;
      this.peers = [];
      this.knocks = [];
      this.terminals = [];
      this.recording = { speak_available: false, recording: false };
      this.calls = [];
    },
  };
  return backend;
}

function startMockServer(backend) {
  const token = crypto.randomBytes(16).toString('hex');

  const server = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const pathname = url.pathname;

    res.setHeader('Content-Security-Policy', STRICT_CSP);
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Referrer-Policy', 'no-referrer');

    if (req.method === 'GET' && (pathname === '/room' || pathname === '/room/')) {
      const html = fs.readFileSync(path.join(BUNDLE_DIR, 'index.html'));
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(html);
      return;
    }

    if (req.method === 'GET' && pathname.startsWith('/room/')) {
      const rel = pathname.slice('/room/'.length);
      if (!rel || rel.includes('..') || rel.includes('\\')) {
        res.writeHead(400);
        res.end('bad path');
        return;
      }
      const full = path.join(BUNDLE_DIR, rel);
      if (!fs.existsSync(full) || !fs.statSync(full).isFile()) {
        res.writeHead(404);
        res.end('not found');
        return;
      }
      const ext = path.extname(full).toLowerCase();
      res.writeHead(200, { 'Content-Type': CONTENT_TYPES[ext] || 'application/octet-stream' });
      res.end(fs.readFileSync(full));
      return;
    }

    if (pathname.startsWith('/api/')) {
      if (req.headers['x-owo-token'] !== token) {
        res.writeHead(401, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'missing or invalid X-OwO-Token' }));
        return;
      }

      const chunks = [];
      req.on('data', (c) => chunks.push(c));
      req.on('end', () => {
        const raw = Buffer.concat(chunks).toString('utf-8');
        const body = raw ? JSON.parse(raw) : {};
        handleApi(pathname, req.method, body, backend, res);
      });
      return;
    }

    res.writeHead(404);
    res.end('not found');
  });

  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      resolve({ server, port: addr.port, token });
    });
  });
}

function sendJson(res, status, obj) {
  res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8' });
  res.end(JSON.stringify(obj));
}

function handleApi(pathname, method, body, backend, res) {
  if (pathname === '/api/theme' && method === 'GET') {
    sendJson(res, 200, { active_preset: backend.theme });
    return;
  }
  if (pathname === '/api/theme' && method === 'POST') {
    backend.theme = body.preset || 'owo_brass';
    sendJson(res, 200, { active_preset: backend.theme });
    return;
  }
  if (pathname === '/api/approve/confirm' && method === 'POST') {
    backend.calls.push({ tool: 'approve_confirm', body });
    if (body.decision === 'deny') {
      backend.knocks = backend.knocks.filter((k) => k.approval_id !== body.id);
    }
    sendJson(res, 200, { ok: true, id: body.id, decision: body.decision });
    return;
  }

  if (!pathname.startsWith('/api/svc/room/')) {
    sendJson(res, 404, { error: 'unknown api endpoint' });
    return;
  }

  const tool = pathname.slice('/api/svc/room/'.length);
  backend.calls.push({ tool, body });

  if (backend.daemonMode === 'offline') {
    sendJson(res, 503, { error: 'owo-roomd socket unavailable' });
    return;
  }
  if (backend.daemonMode === 'starting' && tool === 'status') {
    sendJson(res, 200, {
      daemon_state: 'starting',
      message: 'OwO Room daemon (owo-roomd) is starting up...',
    });
    return;
  }

  switch (tool) {
    case 'status':
      sendJson(res, 200, {
        service: 'room',
        version: '0.1.0',
        active_call: Boolean(backend.room),
        room: backend.room,
        peer_count: backend.peers.length,
        shared_terminal_count: backend.terminals.length,
        recording_active: backend.recording.recording,
        ingress_status: backend.ingressStatus,
      });
      return;
    case 'list_peers':
      sendJson(res, 200, { peers: backend.peers });
      return;
    case 'get_recording_state':
      sendJson(res, 200, {
        speak_available: backend.recording.speak_available,
        recording: backend.recording.recording,
        require_visible_indicator: true,
      });
      return;
    case 'speak_meeting_start':
      backend.recording = { speak_available: true, recording: true };
      sendJson(res, 200, {
        status: 'started',
        transport: 'owod',
        active: true,
        require_visible_indicator: true,
      });
      return;
    case 'speak_meeting_stop':
      backend.recording = { speak_available: true, recording: false };
      sendJson(res, 200, {
        status: 'stopped',
        transport: 'owod',
        active: false,
        require_visible_indicator: true,
      });
      return;
    case 'list_shared_terminals':
      sendJson(res, 200, { terminals: backend.terminals, allow_unapproved_remote_input: false });
      return;
    case 'list_approvals':
      sendJson(res, 200, { approvals: backend.knocks });
      return;
    case 'start_room': {
      const mode = body.private ? 'serve' : body.lan ? 'lan' : body.url ? 'custom' : 'funnel';
      backend.room = {
        room_id: 'rm_test_01',
        ingress: mode,
        max_peers: body.max_peers || 5,
        join_link: 'https://owoworkshop.dev/room/rm_test_01#cap_secret_fragment',
        host_call_url: 'https://host.example.ts.net/call/rm_test_01#host_cap',
      };
      backend.ingressStatus = { available: true, mode, reason: '' };
      sendJson(res, 200, { status: 'started', room: backend.room });
      return;
    }
    case 'stop_room':
      backend.room = null;
      backend.peers = [];
      backend.knocks = [];
      backend.terminals = [];
      sendJson(res, 200, { status: 'stopped' });
      return;
    case 'admit_peer': {
      const knock = backend.knocks.find((k) => {
        const meta = k.metadata || {};
        return (
          (body.peer_id && (k.peer_id === body.peer_id || meta.peer_id === body.peer_id)) ||
          (body.knock_id && (k.knock_id === body.knock_id || meta.knock_id === body.knock_id))
        );
      });
      const knockMeta = (knock && knock.metadata) || {};
      const peerId = body.peer_id || (knock && knock.peer_id) || knockMeta.peer_id || 'peer-unknown';
      backend.knocks = backend.knocks.filter((k) => {
        const meta = k.metadata || {};
        return (
          k.peer_id !== peerId &&
          meta.peer_id !== peerId &&
          k.knock_id !== body.knock_id &&
          meta.knock_id !== body.knock_id
        );
      });
      backend.peers.push({
        peer_id: peerId,
        display_name: (knock && knock.display_name) || knockMeta.display_name || peerId,
        admitted_at_unix_ms: Date.now(),
      });
      sendJson(res, 200, { status: 'admitted', peer_id: peerId });
      return;
    }
    case 'reject_knock':
      backend.knocks = backend.knocks.filter((k) => {
        const meta = k.metadata || {};
        return k.knock_id !== body.knock_id && meta.knock_id !== body.knock_id && k.peer_id !== body.knock_id;
      });
      sendJson(res, 200, { status: 'rejected' });
      return;
    case 'kick_peer':
      backend.peers = backend.peers.filter((p) => p.peer_id !== body.peer_id);
      sendJson(res, 200, { status: 'kicked', peer_id: body.peer_id });
      return;
    case 'share_terminal':
      backend.terminals.push({
        pane_id: body.pane_id,
        read_only: body.read_only !== false,
        remote_input_granted: false,
        shared_at_unix_ms: Date.now(),
      });
      sendJson(res, 200, { status: 'shared', pane_id: body.pane_id });
      return;
    case 'revoke_terminal_share':
      backend.terminals = backend.terminals.filter((t) => t.pane_id !== body.pane_id);
      sendJson(res, 200, { status: 'revoked', pane_id: body.pane_id });
      return;
    default:
      sendJson(res, 404, { error: `unhandled tool ${tool}` });
  }
}

async function run() {
  const { chromium } = loadPlaywright();
  const backend = createMockBackend();
  const { server, port, token } = await startMockServer(backend);
  const screenshotDir = process.env.OWO_E2E_SCREENSHOT_DIR || '';
  if (screenshotDir) {
    fs.mkdirSync(screenshotDir, { recursive: true });
  }

  const browser = await chromium.launch({ headless: true });
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();

  const consoleErrors = [];
  const pageErrors = [];
  const cspViolations = [];

  page.on('console', (msg) => {
    if (msg.type() === 'error') {
      consoleErrors.push(msg.text());
    }
  });
  page.on('pageerror', (err) => {
    pageErrors.push(String(err));
  });

  await page.addInitScript(() => {
    window.__cspViolations = [];
    document.addEventListener('securitypolicyviolation', (ev) => {
      window.__cspViolations.push({
        blockedURI: ev.blockedURI,
        violatedDirective: ev.violatedDirective,
      });
    });

    window.__copiedText = null;
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text) => {
          window.__copiedText = text;
        },
      },
    });

    window.__openedUrls = [];
    window.open = (url, target, features) => {
      window.__openedUrls.push({ url, target, features });
      return { closed: false };
    };
  });

  try {
    // 1. Load under STRICT_CSP, verify #t=<token> scrubbed from location.hash, and assert zero errors / violations.
    await page.goto(`http://127.0.0.1:${port}/room#t=${token}`, { waitUntil: 'networkidle' });
    await page.waitForSelector('.owo-product-badge');
    const hashAfterBoot = await page.evaluate(() => location.hash);
    assert.equal(hashAfterBoot, '', 'loopback bearer token must be scrubbed from location.hash');

    // 2. Iterate all 9 OwOUI.PRESETS themes.
    const presets = await page.evaluate(() => Array.from(window.OwOUI.PRESETS));
    assert.equal(presets.length, 9, 'expected 9 OwOUI.PRESETS');
    for (const preset of presets) {
      await page.selectOption('#theme-select', preset);
      const themeState = await page.evaluate(() => ({
        attr: document.documentElement.dataset.owoTheme,
        scheme: document.querySelector('meta[name="color-scheme"]')?.getAttribute('content'),
        bg: getComputedStyle(document.documentElement).getPropertyValue('--owo-bg-window').trim(),
        accent: getComputedStyle(document.documentElement).getPropertyValue('--owo-accent-text').trim(),
      }));
      assert.equal(themeState.attr, preset, `theme attr mismatch for ${preset}`);
      const expectedScheme = preset === 'slate_light' || preset === 'monochrome_light' ? 'light' : 'dark';
      assert.equal(themeState.scheme, expectedScheme, `color-scheme mismatch for ${preset}`);
      assert.ok(themeState.bg.length > 0, `--owo-bg-window token empty for ${preset}`);
      assert.ok(themeState.accent.length > 0, `--owo-accent-text token empty for ${preset}`);
    }
    await page.selectOption('#theme-select', 'owo_brass');

    // 3. Start Room -> select ingress -> Copy Universal Join Link -> Open Host Call Tab -> Stop Room.
    await page.selectOption('#ingress-select', 'serve');
    await page.click('#btn-start-room');
    await page.waitForFunction(() => document.getElementById('join-link-input').value.includes('#cap_secret_fragment'));
    await page.click('#btn-copy-link');
    const copied = await page.evaluate(() => window.__copiedText);
    assert.equal(copied, 'https://owoworkshop.dev/room/rm_test_01#cap_secret_fragment');

    await page.click('#btn-open-call-tab');
    const opened = await page.evaluate(() => window.__openedUrls);
    assert.equal(opened.length, 1);
    assert.equal(opened[0].url, 'https://host.example.ts.net/call/rm_test_01#host_cap');

    await page.click('#btn-stop-room');
    await page.waitForFunction(() => document.getElementById('room-status-pill').textContent.includes('Idle'));

    // Restart room for knock, peer roster, REC, and terminal tests.
    await page.selectOption('#ingress-select', 'funnel');
    await page.click('#btn-start-room');
    await page.waitForFunction(() => document.getElementById('room-status-pill').textContent.includes('Active'));

    // 4. Knocking guests (using real owo-roomd nested ApprovalCard.metadata shape) -> Pillar 5 OwOUI.confirmApproval for Approve and Deny.
    backend.knocks.push(
      {
        approval_id: 'apr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        action: 'owo_room_admit_peer',
        state: 'pending',
        metadata: {
          knock_id: 'knk_alice',
          peer_id: 'peer-alice',
          display_name: 'Alice',
          fingerprint: 'fp-alice-1234',
          user_agent: 'Safari/18',
        },
      },
      {
        approval_id: 'apr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
        action: 'owo_room_admit_peer',
        state: 'pending',
        metadata: {
          knock_id: 'knk_mallory',
          peer_id: 'peer-mallory',
          display_name: 'Mallory',
          fingerprint: 'fp-mallory-9999',
          user_agent: 'Chrome/132',
        },
      }
    );
    await page.click('#btn-refresh');
    await page.waitForSelector('[data-knock-id="knk_alice"]');

    if (screenshotDir) {
      await page.screenshot({ path: path.join(screenshotDir, 'room-active-knocks.png'), fullPage: true });
    }

    // Approve Alice via Pillar 5 OwOUI.confirmApproval modal.
    await page.click('[data-knock-id="knk_alice"] .owo-btn-primary');
    await page.waitForSelector('.owo-approval[role="dialog"]');
    await page.click('.owo-approval .owo-btn-primary');
    await page.waitForSelector('[data-peer-id="peer-alice"]');

    // Deny Mallory via Pillar 5 OwOUI.confirmApproval modal.
    await page.click('[data-knock-id="knk_mallory"] .owo-btn-primary');
    await page.waitForSelector('.owo-approval[role="dialog"]');
    await page.click('.owo-approval .owo-btn:not(.owo-btn-primary)');
    await page.waitForFunction(() => !document.querySelector('[data-knock-id="knk_mallory"]'));
    const malloryAdmitted = await page.$('[data-peer-id="peer-mallory"]');
    assert.equal(malloryAdmitted, null, 'denied guest must not enter peer roster');

    // 5. Peer roster Kick removes Alice.
    await page.click('[data-peer-id="peer-alice"] .owo-btn-danger');
    await page.waitForFunction(() => !document.querySelector('[data-peer-id="peer-alice"]'));

    // 6. OwO Speak REC pill: hidden when speak_available: false, active when recording: true,
    //    and 1-click toggle invokes speak_meeting_stop / speak_meeting_start.
    let recHidden = await page.$eval('#speak-rec-pill', (el) => el.classList.contains('is-hidden'));
    assert.equal(recHidden, true, 'REC pill must be hidden when speak_available is false');

    backend.recording = { speak_available: true, recording: true };
    await page.click('#btn-refresh');
    await page.waitForFunction(() => !document.getElementById('speak-rec-pill').classList.contains('is-hidden'));
    const recText = await page.textContent('#speak-rec-pill');
    assert.ok(recText.includes('REC ACTIVE'), `expected REC ACTIVE, got ${recText}`);

    // 1-click toggle while active -> speak_meeting_stop -> Speak Ready
    await page.click('#speak-rec-pill');
    await page.waitForFunction(() => document.getElementById('speak-rec-pill').textContent.includes('Speak Ready'));
    assert.ok(
      backend.calls.some((c) => c.tool === 'speak_meeting_stop'),
      '1-click REC pill toggle must invoke speak_meeting_stop when active'
    );

    // 1-click toggle while idle -> speak_meeting_start -> REC ACTIVE
    await page.click('#speak-rec-pill');
    await page.waitForFunction(() => document.getElementById('speak-rec-pill').textContent.includes('REC ACTIVE'));
    assert.ok(
      backend.calls.some((c) => c.tool === 'speak_meeting_start'),
      '1-click REC pill toggle must invoke speak_meeting_start when idle'
    );

    // 7. Degraded & capacity states: room at capacity (5/5), ingress unavailable, daemon starting, daemon offline.
    backend.peers = [1, 2, 3, 4, 5].map((n) => ({
      peer_id: `peer-${n}`,
      display_name: `Peer ${n}`,
      admitted_at_unix_ms: Date.now(),
    }));
    await page.click('#btn-refresh');
    await page.waitForFunction(() => !document.getElementById('banner-capacity').classList.contains('is-hidden'));
    const capText = await page.textContent('#banner-capacity');
    assert.ok(capText.includes('5/5'), `expected 5/5 capacity banner, got ${capText}`);

    backend.ingressStatus = {
      available: false,
      mode: 'funnel',
      reason: 'Tailscale not logged in / Funnel disabled',
    };
    await page.click('#btn-refresh');
    await page.waitForFunction(() => !document.getElementById('banner-ingress').classList.contains('is-hidden'));

    // 8. Phase 3 terminal share + global Kill-Switch.
    backend.ingressStatus = { available: true, mode: 'funnel', reason: '' };
    backend.terminals = [
      { pane_id: 'pane-watch-1', read_only: true, remote_input_granted: false, shared_at_unix_ms: Date.now() },
      { pane_id: 'pane-drive-2', read_only: false, remote_input_granted: true, shared_at_unix_ms: Date.now() },
    ];
    await page.click('#btn-refresh');
    await page.waitForSelector('[data-pane-id="pane-watch-1"]');
    await page.waitForSelector('[data-pane-id="pane-drive-2"]');

    if (screenshotDir) {
      await page.screenshot({ path: path.join(screenshotDir, 'room-active-terminals-rec.png'), fullPage: true });
    }

    await page.click('#btn-kill-switch');
    await page.waitForFunction(() => document.getElementById('room-status-pill').textContent.includes('Idle'));
    assert.equal(backend.terminals.length, 0, 'Kill-Switch must revoke all shared terminals');
    assert.equal(backend.room, null, 'Kill-Switch must stop the active room');

    // Daemon starting & offline banners.
    backend.daemonMode = 'starting';
    await page.click('#btn-refresh');
    await page.waitForFunction(() => document.getElementById('room-status-pill').textContent.includes('Starting'));
    assert.equal(await page.$eval('#banner-daemon', (el) => el.classList.contains('is-hidden')), false);

    // Assert zero console.error before intentionally provoking a 503 daemon-offline response.
    assert.deepEqual(consoleErrors, [], `unexpected console.error: ${consoleErrors.join('; ')}`);

    backend.daemonMode = 'offline';
    await page.click('#btn-refresh');
    await page.waitForFunction(() => document.getElementById('room-status-pill').textContent.includes('Offline'));
    assert.equal(await page.$eval('#banner-daemon', (el) => el.classList.contains('is-hidden')), false);

    // Final strict-CSP & page error assertions (allow only Chromium's expected 503 network log from offline probe).
    const unexpectedConsoleErrors = consoleErrors.filter((line) => !line.includes('503 (Service Unavailable)'));
    const pageCsp = await page.evaluate(() => window.__cspViolations);
    cspViolations.push(...pageCsp);

    assert.deepEqual(unexpectedConsoleErrors, [], `unexpected console.error: ${unexpectedConsoleErrors.join('; ')}`);
    assert.deepEqual(pageErrors, [], `unexpected pageerror: ${pageErrors.join('; ')}`);
    assert.deepEqual(cspViolations, [], `unexpected CSP violations: ${JSON.stringify(cspViolations)}`);

    console.log('OK: all Playwright E2E assertions passed (9 themes, STRICT_CSP, Pillar 5 knocks, peers, REC, degraded/5-5, Kill-Switch)');
  } finally {
    await browser.close();
    server.close();
  }
}

run().catch((err) => {
  console.error('FAIL:', err);
  process.exit(1);
});
