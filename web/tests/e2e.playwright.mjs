// Playwright E2E test suite for OwO Room WebRTC Call SPA (`web/call/`).
// Runs in real Chromium with fake media devices and zero external network access.
// Usage:
//   NODE_PATH=/path/to/node_modules node web/tests/e2e.playwright.mjs

import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WEB_CALL_DIR = path.resolve(__dirname, '../call');

const SPA_CSP_HEADER =
  "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'";
const SPA_ROOM_ENTRY_CSP_HEADER =
  "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'";
const SPA_PERMISSIONS_POLICY =
  'camera=(self), microphone=(self), display-capture=(self), geolocation=(), payment=(), usb=()';

const MIME_BY_EXT = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.wasm': 'application/wasm',
  '.woff2': 'font/woff2',
  '.txt': 'text/plain; charset=utf-8',
  '.svg': 'image/svg+xml',
};

// Minimal RFC 6455 WebSocket framing for Node stdlib (zero npm dependencies).
class MiniWs {
  constructor(socket) {
    this.socket = socket;
    this.buffer = Buffer.alloc(0);
    this.closed = false;
    this.listeners = { message: [], close: [] };
    socket.on('data', (chunk) => this._onData(chunk));
    socket.on('close', () => {
      if (!this.closed) {
        this.closed = true;
        for (const fn of this.listeners.close) fn();
      }
    });
    socket.on('error', () => {
      if (!this.closed) {
        this.closed = true;
        for (const fn of this.listeners.close) fn();
      }
    });
  }

  on(ev, fn) {
    this.listeners[ev].push(fn);
  }

  sendJson(obj) {
    if (this.closed) return;
    const payload = Buffer.from(JSON.stringify(obj), 'utf8');
    this._sendFrame(0x1, payload);
  }

  close(code = 1000, reason = '') {
    if (this.closed) return;
    this.closed = true;
    const reasonBuf = Buffer.from(reason, 'utf8');
    const payload = Buffer.alloc(2 + reasonBuf.length);
    payload.writeUInt16BE(code, 0);
    reasonBuf.copy(payload, 2);
    this._sendFrame(0x8, payload);
    this.socket.end();
  }

  _sendFrame(opcode, payload) {
    const len = payload.length;
    let header;
    if (len < 126) {
      header = Buffer.from([0x80 | opcode, len]);
    } else if (len < 65536) {
      header = Buffer.alloc(4);
      header[0] = 0x80 | opcode;
      header[1] = 126;
      header.writeUInt16BE(len, 2);
    } else {
      header = Buffer.alloc(10);
      header[0] = 0x80 | opcode;
      header[1] = 127;
      header.writeBigUInt64BE(BigInt(len), 2);
    }
    this.socket.write(Buffer.concat([header, payload]));
  }

  _onData(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    while (this.buffer.length >= 2) {
      const b0 = this.buffer[0];
      const b1 = this.buffer[1];
      const opcode = b0 & 0x0f;
      const masked = (b1 & 0x80) !== 0;
      let len = b1 & 0x7f;
      let offset = 2;
      if (len === 126) {
        if (this.buffer.length < 4) return;
        len = this.buffer.readUInt16BE(2);
        offset = 4;
      } else if (len === 127) {
        if (this.buffer.length < 10) return;
        len = Number(this.buffer.readBigUInt64BE(2));
        offset = 10;
      }
      const maskLen = masked ? 4 : 0;
      if (this.buffer.length < offset + maskLen + len) return;
      const mask = masked ? this.buffer.subarray(offset, offset + 4) : null;
      const payload = Buffer.from(this.buffer.subarray(offset + maskLen, offset + maskLen + len));
      this.buffer = this.buffer.subarray(offset + maskLen + len);
      if (mask) {
        for (let i = 0; i < payload.length; i += 1) {
          payload[i] ^= mask[i % 4];
        }
      }
      if (opcode === 0x8) {
        this.closed = true;
        this.socket.end();
        for (const fn of this.listeners.close) fn();
      } else if (opcode === 0x9) {
        this._sendFrame(0xa, payload);
      } else if (opcode === 0x1) {
        const text = payload.toString('utf8');
        for (const fn of this.listeners.message) fn(text);
      }
    }
  }
}

function startHarnessServer() {
  const roomId = 'test-room-11';
  const validGuestToken = 'guest-cap-secret-256bit';
  const validHostToken = 'host-seat-secret-256bit';
  const httpRequests = [];
  const wsPayloads = [];
  const admitted = new Map();
  const lobby = new Map();
  let nextPeerSeq = 1;
  let recording = false;
  let forceCloseMode = null; // 'room_full' | 'lobby_full' | null

  const server = http.createServer((req, res) => {
    httpRequests.push(req.url || '');
    res.setHeader('Content-Security-Policy', SPA_CSP_HEADER);
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Referrer-Policy', 'no-referrer');
    res.setHeader('Permissions-Policy', SPA_PERMISSIONS_POLICY);

    const parsed = new URL(req.url || '/', 'http://127.0.0.1');
    if (parsed.pathname === `/r/${roomId}`) {
      res.setHeader('Content-Security-Policy', SPA_ROOM_ENTRY_CSP_HEADER);
      res.setHeader('Cache-Control', 'no-store');
      res.setHeader('Content-Type', 'text/html; charset=utf-8');
      res.end(fs.readFileSync(path.join(WEB_CALL_DIR, 'index.html')));
      return;
    }
    if (parsed.pathname.startsWith('/assets/')) {
      const rel = parsed.pathname.slice('/assets/'.length);
      if (rel.includes('..') || rel.startsWith('/') || rel.includes('\\')) {
        res.statusCode = 404;
        res.end('not found');
        return;
      }
      const full = path.join(WEB_CALL_DIR, rel);
      if (!fs.existsSync(full) || !fs.statSync(full).isFile()) {
        res.statusCode = 404;
        res.end('not found');
        return;
      }
      const ext = path.extname(full);
      res.setHeader('Content-Type', MIME_BY_EXT[ext] || 'application/octet-stream');
      res.end(fs.readFileSync(full));
      return;
    }
    res.statusCode = 404;
    res.end('not found');
  });

  const ptySockets = [];
  const ptyStdinFrames = [];

  server.on('upgrade', (req, socket) => {
    httpRequests.push(`WS:${req.url || ''}`);
    const key = req.headers['sec-websocket-key'];
    const accept = crypto
      .createHash('sha1')
      .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
      .digest('base64');
    socket.write(
      'HTTP/1.1 101 Switching Protocols\r\n' +
        'Upgrade: websocket\r\n' +
        'Connection: Upgrade\r\n' +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );

    const ws = new MiniWs(socket);
    if ((req.url || '').startsWith('/ws/pty/')) {
      ptySockets.push(ws);
      ws.sendJson({ type: 'resize', cols: 120, rows: 36 });
      ws.sendJson({
        type: 'output',
        data: Buffer.from('\x1b[32mowo-mux$ \x1b[0mready\r\n', 'utf8').toString('base64'),
      });
      ws.on('message', (raw) => {
        const frame = JSON.parse(raw);
        if (frame.type === 'stdin') {
          ptyStdinFrames.push(Buffer.from(frame.data, 'base64').toString('utf8'));
        }
      });
      return;
    }
    let peerId = null;

    ws.on('message', (raw) => {
      const msg = JSON.parse(raw);
      wsPayloads.push(msg);

      if (msg.type === 'host_join') {
        if (forceCloseMode === 'room_full') {
          ws.close(4009, 'room full');
          return;
        }
        if (msg.host_seat_token !== validHostToken) {
          ws.close(4001, 'invalid host seat token');
          return;
        }
        peerId = `peer-${nextPeerSeq++}`;
        const existing = Array.from(admitted.values()).map((p) => p.summary);
        const summary = { peer_id: peerId, display_name: msg.display_name, role: 'host' };
        admitted.set(peerId, { ws, summary });
        ws.sendJson({
          type: 'admitted',
          peer_id: peerId,
          session_token: `sess-${peerId}`,
          ice_servers: [],
          peers: existing,
        });
        if (recording) {
          ws.sendJson({ type: 'recording_status', recording: true });
        }
        for (const [id, other] of admitted.entries()) {
          if (id !== peerId) other.ws.sendJson({ type: 'peer_joined', peer: summary });
        }
        return;
      }

      if (msg.type === 'knock') {
        if (forceCloseMode === 'lobby_full') {
          ws.close(4009, 'lobby full');
          return;
        }
        if (forceCloseMode === 'room_full') {
          ws.close(4009, 'room full');
          return;
        }
        if (msg.capability_token !== validGuestToken) {
          ws.close(4001, 'invalid capability token');
          return;
        }
        peerId = `peer-${nextPeerSeq++}`;
        const approvalId = `appr-${peerId}`;
        lobby.set(peerId, { ws, displayName: msg.display_name, approvalId });
        ws.sendJson({ type: 'lobby_waiting', peer_id: peerId, approval_id: approvalId });
        return;
      }

      if (msg.type === 'signal_offer' || msg.type === 'signal_answer' || msg.type === 'signal_ice') {
        const target = admitted.get(msg.to);
        if (target && peerId) {
          const out = { ...msg, from: peerId };
          delete out.to;
          target.ws.sendJson(out);
        }
      }
    });

    ws.on('close', () => {
      if (!peerId) return;
      lobby.delete(peerId);
      if (admitted.delete(peerId)) {
        for (const other of admitted.values()) {
          other.ws.sendJson({ type: 'peer_left', peer_id: peerId, reason: 'disconnected' });
        }
      }
    });
  });

  function admitAllLobby() {
    for (const [peerId, entry] of Array.from(lobby.entries())) {
      lobby.delete(peerId);
      const existing = Array.from(admitted.values()).map((p) => p.summary);
      const summary = { peer_id: peerId, display_name: entry.displayName, role: 'guest' };
      admitted.set(peerId, { ws: entry.ws, summary });
      entry.ws.sendJson({
        type: 'admitted',
        peer_id: peerId,
        session_token: `sess-${peerId}`,
        ice_servers: [],
        peers: existing,
      });
      if (recording) {
        entry.ws.sendJson({ type: 'recording_status', recording: true });
      }
      for (const [id, other] of admitted.entries()) {
        if (id !== peerId) other.ws.sendJson({ type: 'peer_joined', peer: summary });
      }
    }
  }

  function setRecording(next) {
    recording = next;
    for (const peer of admitted.values()) {
      peer.ws.sendJson({ type: 'recording_status', recording });
    }
  }

  function broadcastRoomEnded() {
    for (const peer of admitted.values()) {
      peer.ws.close(1001, 'room closed');
    }
    admitted.clear();
  }

  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      resolve({
        baseUrl: `http://127.0.0.1:${addr.port}`,
        roomId,
        validGuestToken,
        validHostToken,
        httpRequests,
        wsPayloads,
        admitted,
        lobby,
        admitAllLobby,
        setRecording,
        broadcastRoomEnded,
        setForceCloseMode: (m) => {
          forceCloseMode = m;
        },
        ptySockets,
        ptyStdinFrames,
        close: () => new Promise((r) => server.close(r)),
      });
    });
  });
}

async function run() {
  const require = createRequire(import.meta.url);
  const { chromium } = require('playwright-core');
  const harness = await startHarnessServer();

  const browser = await chromium.launch({
    headless: true,
    args: [
      '--use-fake-ui-for-media-stream',
      '--use-fake-device-for-media-stream',
      '--autoplay-policy=no-user-gesture-required',
    ],
  });

  const externalRequests = [];
  const cspViolations = [];

  async function newTrackedPage() {
    const context = await browser.newContext();
    const page = await context.newPage();
    page.on('request', (req) => {
      const url = req.url();
      if (!url.startsWith(harness.baseUrl) && !url.startsWith('data:') && !url.startsWith('blob:')) {
        externalRequests.push(url);
      }
    });
    page.on('console', (msg) => {
      const text = msg.text();
      if (text.includes('Content Security Policy') || text.includes('Refused to')) {
        cspViolations.push(text);
      }
    });
    page.on('pageerror', (err) => {
      cspViolations.push(`PAGEERROR: ${err.message}`);
    });
    return { context, page };
  }

  try {
    // 1. Host-tab auto-admit + strict CSP header check + fragment scrubbing
    const host = await newTrackedPage();
    const resp = await host.page.goto(
      `${harness.baseUrl}/r/${harness.roomId}#h=${harness.validHostToken}`,
    );
    assert.equal(resp.status(), 200);
    const csp = resp.headers()['content-security-policy'];
    assert.equal(csp, SPA_ROOM_ENTRY_CSP_HEADER);
    assert.ok(!csp.includes('wss:') && !csp.includes('ws:') && csp.includes("connect-src 'self'"));
    assert.equal(resp.headers()['x-content-type-options'], 'nosniff');
    assert.equal(resp.headers()['referrer-policy'], 'no-referrer');
    assert.equal(resp.headers()['permissions-policy'], SPA_PERMISSIONS_POLICY);

    // Fail-closed host Join Confirmation Sheet (no silent auto-join)
    await host.page.waitForSelector('#lobby-view:not(.is-hidden)', { timeout: 5000 });
    assert.equal(await host.page.evaluate(() => window.location.hash), '');
    await host.page.click('#knock-submit-btn');
    await host.page.waitForSelector('#call-view:not(.is-hidden)', { timeout: 5000 });

    // 2. Guest 1 knocks with XSS payload display name, scrubs #k=, waits in lobby, gets admitted
    const guest1 = await newTrackedPage();
    const xssName = '<script>window.__xss=1</script>';
    await guest1.page.goto(
      `${harness.baseUrl}/r/${harness.roomId}#k=${harness.validGuestToken}`,
    );
    await guest1.page.waitForSelector('#lobby-view:not(.is-hidden)', { timeout: 5000 });
    assert.equal(await guest1.page.evaluate(() => window.location.hash), '');
    await guest1.page.fill('#display-name-input', xssName);
    await guest1.page.click('#knock-submit-btn');
    await guest1.page.waitForSelector('#lobby-waiting-status:not(.is-hidden)', { timeout: 5000 });

    // Guest 2 knocks
    const guest2 = await newTrackedPage();
    await guest2.page.goto(
      `${harness.baseUrl}/r/${harness.roomId}#k=${harness.validGuestToken}`,
    );
    await guest2.page.waitForSelector('#lobby-view:not(.is-hidden)', { timeout: 5000 });
    await guest2.page.fill('#display-name-input', 'Alice');
    await guest2.page.click('#knock-submit-btn');
    await guest2.page.waitForSelector('#lobby-waiting-status:not(.is-hidden)', { timeout: 5000 });

    // Verify secret never appeared in any HTTP request or WS URL query string
    for (const reqUrl of harness.httpRequests) {
      assert.ok(!reqUrl.includes(harness.validGuestToken), `Secret leaked in URL: ${reqUrl}`);
      assert.ok(!reqUrl.includes(harness.validHostToken), `Host secret leaked in URL: ${reqUrl}`);
    }
    assert.ok(
      harness.wsPayloads.some((p) => p.type === 'knock' && p.capability_token === harness.validGuestToken),
      'Expected guest token strictly inside WSS Knock payload',
    );

    // Admit both guests -> 3-peer full mesh
    harness.admitAllLobby();
    await guest1.page.waitForSelector('#call-view:not(.is-hidden)', { timeout: 5000 });
    await guest2.page.waitForSelector('#call-view:not(.is-hidden)', { timeout: 5000 });

    // Wait for 3 tiles on all 3 pages
    for (const p of [host.page, guest1.page, guest2.page]) {
      await p.waitForFunction(
        () => document.querySelectorAll('#peer-grid .peer-tile').length === 3,
        null,
        { timeout: 10000 },
      );
    }

    // Verify XSS stayed inert text on host & guest2
    for (const p of [host.page, guest1.page, guest2.page]) {
      const xssVal = await p.evaluate(() => window.__xss);
      assert.equal(xssVal, undefined, 'XSS executed!');
    }
    const hostTileNames = await host.page.evaluate(() =>
      Array.from(document.querySelectorAll('.peer-name-pill')).map((el) => el.textContent),
    );
    assert.ok(hostTileNames.includes(xssName), 'Expected inert XSS display name via textContent');

    // Verify real WebRTC offer/answer/ICE signaling occurred across the 3-peer mesh
    await host.page.waitForFunction(
      () => document.querySelectorAll('#peer-grid video').length === 3,
      null,
      { timeout: 5000 },
    );
    assert.ok(
      harness.wsPayloads.some((p) => p.type === 'signal_offer'),
      'Expected WebRTC signal_offer across mesh',
    );
    assert.ok(
      harness.wsPayloads.some((p) => p.type === 'signal_answer'),
      'Expected WebRTC signal_answer across mesh',
    );

    // Verify responsive 1..5 peer grid has zero overflow/clipping
    const gridOverflow = await host.page.evaluate(() => {
      const grid = document.getElementById('peer-grid');
      const issues = [];
      for (const count of ['1', '2', '3', '4', '5']) {
        grid.dataset.peerCount = count;
        if (grid.scrollWidth > grid.clientWidth + 1 || grid.scrollHeight > grid.clientHeight + 1) {
          issues.push(count);
        }
      }
      grid.dataset.peerCount = '3';
      return issues;
    });
    assert.deepEqual(gridOverflow, [], `Grid overflow at peer counts: ${gridOverflow}`);

    // 3. Controls: mic mute, cam toggle
    await host.page.click('#btn-toggle-mic');
    assert.equal(await host.page.getAttribute('#btn-toggle-mic', 'aria-pressed'), 'true');
    await host.page.click('#btn-toggle-cam');
    assert.equal(await host.page.getAttribute('#btn-toggle-cam', 'aria-pressed'), 'true');

    // 4. Live REC banner: appears immediately, persistent across viewport resizes, non-dismissible
    harness.setRecording(true);
    for (const p of [host.page, guest1.page, guest2.page]) {
      await p.waitForSelector('#rec-banner:not(.is-hidden)', { timeout: 5000 });
      const text = await p.textContent('#rec-banner');
      assert.ok(text.includes('REC · OwO Speak'));
      const dismissButtons = await p.locator('#rec-banner button').count();
      assert.equal(dismissButtons, 0, 'REC banner must have zero dismiss controls');
    }

    // Capture Proof Artifact screenshot if requested
    if (process.env.E2E_SCREENSHOT_PATH) {
      await host.page.setViewportSize({ width: 1280, height: 800 });
      await host.page.screenshot({ path: process.env.E2E_SCREENSHOT_PATH, fullPage: false });
    }

    // Verify REC banner remains visible across viewport resizes
    await host.page.setViewportSize({ width: 640, height: 480 });
    assert.equal(await host.page.isVisible('#rec-banner'), true);

    // 4b. Phase 3 Terminal Co-Working Pane E2E smoke (Watch -> Drive -> Kill-Switch)
    await host.page.setViewportSize({ width: 1280, height: 800 });
    await host.page.evaluate(async () => {
      await window.owoRoomTerminal.open({
        session_id: 42,
        mode: 'watch',
        expires_at_unix_ms: Date.now() + 120_000,
      });
    });
    await host.page.waitForSelector('[data-testid="terminal-cowork-pane"]', { timeout: 5000 });
    assert.equal(await host.page.textContent('[data-testid="pty-mode-pill"]'), 'WATCH (Read-Only)');
    assert.equal(await host.page.textContent('[data-testid="pty-dims"]'), '120 × 36');
    assert.ok((await host.page.textContent('[data-testid="pty-buffer"]')).includes('owo-mux$ ready'));

    // Typing in WATCH mode must emit zero WS stdin frames.
    await host.page.click('.pty-surface');
    await host.page.keyboard.type('blocked');
    assert.equal(harness.ptyStdinFrames.length, 0);

    // Elevate live to DRIVE via grant_updated and confirm stdin flows.
    const ptyWs = harness.ptySockets[harness.ptySockets.length - 1];
    ptyWs.sendJson({
      type: 'grant_updated',
      mode: 'drive',
      expires_at_unix_ms: Date.now() + 300_000,
    });
    await host.page.waitForFunction(
      () => document.querySelector('[data-testid="pty-mode-pill"]')?.textContent === 'DRIVE (Interactive)',
      { timeout: 5000 },
    );
    await host.page.click('.pty-surface');
    await host.page.keyboard.type('ls');
    const deadline = Date.now() + 2000;
    while (!harness.ptyStdinFrames.join('').includes('ls') && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.ok(harness.ptyStdinFrames.join('').includes('ls'));

    // Host Kill-Switch closes PTY pane immediately while WebRTC call & REC banner stay active.
    ptyWs.close(1001, 'kill_switch');
    await host.page.waitForSelector('[data-testid="pty-status-banner"]:not(.is-hidden)', {
      timeout: 5000,
    });
    assert.equal(await host.page.isVisible('#call-view'), true);
    assert.equal(await host.page.isVisible('#rec-banner'), true);

    // 5. Explicit error states: invalid_token, lobby_full (16/16), room_full (5/5), room_ended
    const badTok = await newTrackedPage();
    await badTok.page.goto(`${harness.baseUrl}/r/${harness.roomId}#k=wrong-token`);
    await badTok.page.fill('#display-name-input', 'Mallory');
    await badTok.page.click('#knock-submit-btn');
    await badTok.page.waitForSelector('#status-view[data-status-code="invalid_token"]', {
      timeout: 5000,
    });
    await badTok.context.close();

    harness.setForceCloseMode('lobby_full');
    const lobbyFull = await newTrackedPage();
    await lobbyFull.page.goto(`${harness.baseUrl}/r/${harness.roomId}#k=${harness.validGuestToken}`);
    await lobbyFull.page.fill('#display-name-input', 'Waiter17');
    await lobbyFull.page.click('#knock-submit-btn');
    await lobbyFull.page.waitForSelector('#status-view[data-status-code="lobby_full"]', {
      timeout: 5000,
    });
    assert.ok((await lobbyFull.page.textContent('#status-title')).includes('16/16'));
    await lobbyFull.context.close();

    harness.setForceCloseMode('room_full');
    const roomFull = await newTrackedPage();
    await roomFull.page.goto(`${harness.baseUrl}/r/${harness.roomId}#k=${harness.validGuestToken}`);
    await roomFull.page.fill('#display-name-input', 'Guest6');
    await roomFull.page.click('#knock-submit-btn');
    await roomFull.page.waitForSelector('#status-view[data-status-code="room_full"]', {
      timeout: 5000,
    });
    assert.ok((await roomFull.page.textContent('#status-title')).includes('5/5'));
    await roomFull.context.close();
    harness.setForceCloseMode(null);

    // Broadcast room_ended -> all active peers transition cleanly
    harness.broadcastRoomEnded();
    await host.page.waitForSelector('#status-view[data-status-code="room_ended"]', { timeout: 5000 });

    assert.deepEqual(externalRequests, [], `External network requests detected: ${externalRequests}`);
    assert.deepEqual(cspViolations, [], `CSP/page violations detected: ${cspViolations}`);

    await host.context.close();
    await guest1.context.close();
    await guest2.context.close();
    console.log('Playwright E2E: all checks passed (zero external requests, zero CSP violations, 3-peer mesh, XSS inert, REC banner, error states).');
  } finally {
    await browser.close();
    await harness.close();
  }
}

run().catch((err) => {
  console.error(err);
  process.exit(1);
});
