import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { TerminalBackend } from '../call/terminal/backend.js';
import { TerminalCoWorkPane, formatTtlCountdown } from '../call/terminal/TerminalCoWorkPane.js';
import {
  decodeBase64ToBytes,
  encodeBytesToBase64,
  usePtySocket,
} from '../call/terminal/usePtySocket.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');
const TERMINAL_DIR = path.resolve(__dirname, '../call/terminal');
const WASM_PATH = path.join(TERMINAL_DIR, 'ghostty-web.wasm');

class FakeClassList {
  constructor(el) {
    this.el = el;
    this.set = new Set();
  }

  add(...names) {
    for (const n of names) {
      if (n) this.set.add(n);
    }
    this.el._className = Array.from(this.set).join(' ');
  }

  remove(...names) {
    for (const n of names) {
      this.set.delete(n);
    }
    this.el._className = Array.from(this.set).join(' ');
  }

  toggle(name, force) {
    const shouldAdd = force === undefined ? !this.set.has(name) : Boolean(force);
    if (shouldAdd) this.add(name);
    else this.remove(name);
    return shouldAdd;
  }

  contains(name) {
    return this.set.has(name);
  }
}

class FakeElement {
  constructor(tagName) {
    this.tagName = String(tagName).toUpperCase();
    this.children = [];
    this.parentNode = null;
    this.attributes = new Map();
    this.dataset = {};
    this.listeners = new Map();
    this._className = '';
    this.classList = new FakeClassList(this);
    this._textContent = '';
    this.id = '';
    this.tabIndex = -1;
  }

  get className() {
    return this._className;
  }

  set className(value) {
    this._className = String(value || '');
    this.classList.set = new Set(this._className.split(/\s+/).filter(Boolean));
  }

  get textContent() {
    if (this.children.length === 0) {
      return this._textContent;
    }
    return this.children.map((c) => c.textContent).join('');
  }

  set textContent(value) {
    this.children = [];
    this._textContent = String(value ?? '');
  }

  get firstChild() {
    return this.children[0] || null;
  }

  appendChild(child) {
    child.parentNode = this;
    this.children.push(child);
    return child;
  }

  removeChild(child) {
    const idx = this.children.indexOf(child);
    if (idx >= 0) {
      this.children.splice(idx, 1);
      child.parentNode = null;
    }
    return child;
  }

  replaceChildren(...nodes) {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    this._textContent = '';
    for (const n of nodes) this.appendChild(n);
  }

  remove() {
    if (this.parentNode) {
      this.parentNode.removeChild(this);
    }
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }

  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }

  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set());
    this.listeners.get(type).add(fn);
  }

  removeEventListener(type, fn) {
    if (this.listeners.has(type)) this.listeners.get(type).delete(fn);
  }

  dispatchEvent(event) {
    const set = this.listeners.get(event.type);
    if (!set) return;
    for (const fn of Array.from(set)) {
      fn(event);
    }
  }

  querySelector(selector) {
    const all = [];
    const walk = (node) => {
      for (const child of node.children) {
        all.push(child);
        walk(child);
      }
    };
    walk(this);
    if (selector.startsWith('[data-testid="') && selector.endsWith('"]')) {
      const target = selector.slice('[data-testid="'.length, -2);
      return all.find((el) => el.getAttribute('data-testid') === target) || null;
    }
    if (selector.startsWith('.')) {
      const cls = selector.slice(1);
      return all.find((el) => el.classList.contains(cls)) || null;
    }
    return null;
  }
}

function createFakeDocument() {
  return {
    createElement(tag) {
      return new FakeElement(tag);
    },
  };
}

class FakeWebSocket {
  static instances = [];

  constructor(url) {
    this.url = url;
    this.readyState = 0;
    this.sent = [];
    this.listeners = { open: [], message: [], close: [], error: [] };
    this.closeArgs = null;
    FakeWebSocket.instances.push(this);
  }

  addEventListener(type, fn) {
    if (!this.listeners[type]) this.listeners[type] = [];
    this.listeners[type].push(fn);
  }

  send(data) {
    this.sent.push(data);
  }

  close(code = 1000, reason = '') {
    this.readyState = 3;
    this.closeArgs = { code, reason };
  }

  emitOpen() {
    this.readyState = 1;
    for (const fn of this.listeners.open) fn({});
  }

  emitMessage(obj) {
    const data = typeof obj === 'string' ? obj : JSON.stringify(obj);
    for (const fn of this.listeners.message) fn({ data });
  }

  emitClose(code, reason = '') {
    this.readyState = 3;
    for (const fn of this.listeners.close) fn({ code, reason });
  }
}

test('TerminalBackend selects ghostty-web WASM locally when WASM init succeeds', async () => {
  const wasmBytes = fs.readFileSync(WASM_PATH);
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const backend = new TerminalBackend({
    documentObj: doc,
    loadWasm: async () => new Uint8Array(wasmBytes),
  });

  const selected = await backend.init(container);
  assert.equal(selected, 'ghostty-web');
  assert.equal(backend.rendererName, 'ghostty-web');

  backend.resize(120, 36);
  assert.deepEqual(backend.getDimensions(), { cols: 120, rows: 36 });

  // ANSI escape sequences are stripped/handled cleanly by the WASM kernel.
  backend.write('\x1b[32mhello\x1b[0m world\r\nsecond line');
  const screen = backend.getScreenText();
  assert.match(screen, /hello world/);
  assert.match(screen, /second line/);
  assert.equal(screen.includes('\x1b'), false);

  backend.dispose();
});

test('TerminalBackend falls back gracefully to xterm when ghostty-web WASM fails to load', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const backend = new TerminalBackend({
    documentObj: doc,
    loadWasm: async () => {
      throw new Error('simulated WebAssembly compile failure');
    },
  });

  const selected = await backend.init(container);
  assert.equal(selected, 'xterm');
  assert.equal(backend.rendererName, 'xterm');

  backend.resize(100, 30);
  assert.deepEqual(backend.getDimensions(), { cols: 100, rows: 30 });

  backend.write('\x1b[1mfallback ok\x1b[0m\n');
  assert.match(backend.getScreenText(), /fallback ok/);

  // Input gating: readOnly blocks keystrokes; readOnly=false forwards them.
  const received = [];
  backend.onData((text) => received.push(text));
  backend.setReadOnly(true);
  backend.emitUserInput('blocked');
  assert.equal(received.length, 0);

  backend.setReadOnly(false);
  backend.emitUserInput('ls\r');
  assert.deepEqual(received, ['ls\r']);

  backend.dispose();
});

test('usePtySocket blocks input in watch mode, elevates live on grant_updated, and handles 1008/kill-switch closes', () => {
  FakeWebSocket.instances = [];
  const outputs = [];
  const resizes = [];
  const snapshots = [];

  const controller = usePtySocket({
    sessionId: 42,
    initialMode: 'watch',
    initialExpiresAtUnixMs: 1_800_000_060_000,
    locationObj: { protocol: 'https:', host: 'room.example.ts.net' },
    WebSocketImpl: FakeWebSocket,
    onOutput: (bytes) => outputs.push(new TextDecoder().decode(bytes)),
    onResize: (dims) => resizes.push(dims),
    onStateChange: (snap) => snapshots.push(snap),
  });

  controller.connect();
  assert.equal(FakeWebSocket.instances.length, 1);
  const ws = FakeWebSocket.instances[0];
  assert.equal(ws.url, 'wss://room.example.ts.net/ws/pty/42');

  ws.emitOpen();
  assert.equal(controller.getState().status, 'connected');
  assert.equal(controller.getState().mode, 'watch');

  // Output & authoritative host resize frames.
  ws.emitMessage({ type: 'resize', cols: 120, rows: 36 });
  ws.emitMessage({ type: 'output', data: encodeBytesToBase64(new TextEncoder().encode('prompt$ ')) });
  assert.deepEqual(resizes, [{ cols: 120, rows: 36 }]);
  assert.deepEqual(outputs, ['prompt$ ']);

  // Belt-and-suspenders: 0 WS sends in watch mode.
  assert.equal(controller.sendInput('rm -rf /\n'), false);
  assert.equal(controller.sendInput(new Uint8Array([0x03])), false);
  assert.equal(ws.sent.length, 0);

  // Live grant_updated elevation (Watch -> Drive + refreshed expires_at) without dropping socket.
  ws.emitMessage({
    type: 'grant_updated',
    mode: 'drive',
    expires_at_unix_ms: 1_800_000_360_000,
  });
  assert.equal(controller.getState().mode, 'drive');
  assert.equal(controller.getState().expiresAtUnixMs, 1_800_000_360_000);
  assert.equal(controller.getState().status, 'connected');

  // Now stdin forwarding works.
  assert.equal(controller.sendInput('echo hi\n'), true);
  assert.equal(ws.sent.length, 1);
  const sentFrame = JSON.parse(ws.sent[0]);
  assert.equal(sentFrame.type, 'stdin');
  assert.equal(new TextDecoder().decode(decodeBase64ToBytes(sentFrame.data)), 'echo hi\n');

  // Close 1008 policy violation transitions cleanly to policy_closed and stops sends.
  ws.emitClose(1008, 'watch_mode_stdin_violation');
  assert.equal(controller.getState().status, 'policy_closed');
  assert.equal(controller.sendInput('after-close'), false);
  assert.equal(ws.sent.length, 1);
  assert.ok(snapshots.length >= 4);
});

test('TerminalCoWorkPane renders WATCH/DRIVE pill, live TTL, cols x rows, grant_updated, and Kill-Switch close', async () => {
  FakeWebSocket.instances = [];
  const wasmBytes = fs.readFileSync(WASM_PATH);
  const doc = createFakeDocument();
  const mountEl = doc.createElement('section');

  let fakeNow = 1_800_000_000_000;
  let intervalCb = null;
  let clearedInterval = false;

  const pane = new TerminalCoWorkPane({
    mountEl,
    documentObj: doc,
    sessionId: 77,
    initialMode: 'watch',
    initialExpiresAtUnixMs: fakeNow + 95_000,
    locationObj: { protocol: 'https:', host: 'room.example.ts.net' },
    WebSocketImpl: FakeWebSocket,
    loadWasm: async () => new Uint8Array(wasmBytes),
    nowFn: () => fakeNow,
    setIntervalFn: (cb) => {
      intervalCb = cb;
      return 1;
    },
    clearIntervalFn: () => {
      clearedInterval = true;
    },
  });

  await pane.open();
  const ws = FakeWebSocket.instances[0];
  ws.emitOpen();
  ws.emitMessage({ type: 'resize', cols: 120, rows: 36 });
  ws.emitMessage({ type: 'output', data: encodeBytesToBase64(new TextEncoder().encode('owo-mux ready\n')) });

  const modePill = mountEl.querySelector('[data-testid="pty-mode-pill"]');
  const ttlEl = mountEl.querySelector('[data-testid="pty-ttl"]');
  const dimsEl = mountEl.querySelector('[data-testid="pty-dims"]');
  const rendererEl = mountEl.querySelector('[data-testid="pty-renderer"]');

  assert.equal(modePill.textContent, 'WATCH (Read-Only)');
  assert.equal(modePill.dataset.ptyMode, 'watch');
  assert.equal(ttlEl.textContent, '01:35');
  assert.equal(dimsEl.textContent, '120 × 36');
  assert.equal(rendererEl.textContent, 'ghostty-web');

  // Tick TTL by 5 seconds.
  fakeNow += 5_000;
  assert.equal(typeof intervalCb, 'function');
  intervalCb();
  assert.equal(ttlEl.textContent, '01:30');

  // Live grant_updated elevation -> DRIVE (Interactive) + refreshed expires_at.
  ws.emitMessage({
    type: 'grant_updated',
    mode: 'drive',
    expires_at_unix_ms: fakeNow + 300_000,
  });
  assert.equal(modePill.textContent, 'DRIVE (Interactive)');
  assert.equal(modePill.dataset.ptyMode, 'drive');
  assert.equal(ttlEl.textContent, '05:00');

  // Authoritative host resize event updates cols x rows.
  ws.emitMessage({ type: 'resize', cols: 144, rows: 42 });
  assert.equal(dimsEl.textContent, '144 × 42');

  // Host Kill-Switch (1001 kill_switch) cleanly tears down pane with revoked banner.
  ws.emitClose(1001, 'kill_switch');
  const statusBanner = mountEl.querySelector('[data-testid="pty-status-banner"]');
  assert.equal(statusBanner.classList.contains('is-hidden'), false);
  assert.match(statusBanner.textContent, /revoked|kill-switch/i);
  assert.equal(clearedInterval, true);

  pane.destroy();
});

test('formatTtlCountdown formats positive, zero, and negative remaining durations cleanly', () => {
  assert.equal(formatTtlCountdown(0), '00:00');
  assert.equal(formatTtlCountdown(-5000), '00:00');
  assert.equal(formatTtlCountdown(59_001), '01:00');
  assert.equal(formatTtlCountdown(600_000), '10:00');
});

test('TerminalBackend preserves split CRLF across chunks and ANSI parser state across resize', async () => {
  const wasmBytes = fs.readFileSync(WASM_PATH);
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const backend = new TerminalBackend({
    documentObj: doc,
    loadWasm: async () => new Uint8Array(wasmBytes),
  });
  await backend.init(container);

  // Split \r\n across two output chunks must not erase line 1.
  backend.write('line-one\r');
  backend.write('\nline-two');
  assert.equal(backend.getScreenText(), 'line-one\nline-two');

  // Host resize arriving mid-ANSI escape sequence must not corrupt trailing bytes.
  backend.write('\x1b[32');
  backend.resize(132, 40);
  backend.write('mgreen');
  assert.equal(backend.getScreenText(), 'line-one\nline-twogreen');

  backend.dispose();
});

test('TerminalCoWorkPane destroy() mid-async open() does not leak socket, timer, or fire onClosed', async () => {
  FakeWebSocket.instances = [];
  const wasmBytes = fs.readFileSync(WASM_PATH);
  const doc = createFakeDocument();
  const mountEl = doc.createElement('section');

  let resolveWasm;
  const wasmPromise = new Promise((resolve) => {
    resolveWasm = resolve;
  });
  let onClosedCalls = 0;

  const pane = new TerminalCoWorkPane({
    mountEl,
    documentObj: doc,
    sessionId: 88,
    initialMode: 'watch',
    initialExpiresAtUnixMs: Date.now() + 60_000,
    locationObj: { protocol: 'https:', host: 'room.example.ts.net' },
    WebSocketImpl: FakeWebSocket,
    loadWasm: () => wasmPromise,
    onClosed: () => {
      onClosedCalls += 1;
    },
  });

  const openPromise = pane.open();
  pane.destroy();
  resolveWasm(new Uint8Array(wasmBytes));
  await openPromise;

  assert.equal(FakeWebSocket.instances.length, 0);
  assert.equal(onClosedCalls, 0);
});

test('static security audit: web/call/terminal/ has zero XSS sinks, inline tags, or external CDNs, and owo ui room retains zero-WASM CSP', () => {
  const entries = fs.readdirSync(TERMINAL_DIR);
  assert.ok(entries.includes('ghostty-web.wasm'));
  assert.ok(entries.includes('backend.js'));
  assert.ok(entries.includes('usePtySocket.js'));
  assert.ok(entries.includes('TerminalCoWorkPane.js'));

  const wasmMagic = fs.readFileSync(WASM_PATH).subarray(0, 4);
  assert.deepEqual(Array.from(wasmMagic), [0x00, 0x61, 0x73, 0x6d]);

  const forbidden = [
    'innerHTML',
    'outerHTML',
    'insertAdjacentHTML',
    'document.write(',
    'eval(',
    'new Function(',
    '<script',
    '<style',
    'http://',
    'https://',
  ];

  for (const name of entries) {
    if (!name.endsWith('.js') && !name.endsWith('.mjs') && !name.endsWith('.css')) continue;
    const text = fs.readFileSync(path.join(TERMINAL_DIR, name), 'utf8');
    for (const bad of forbidden) {
      assert.equal(
        text.includes(bad),
        false,
        `web/call/terminal/${name} must not contain forbidden pattern ${bad}`,
      );
    }
  }

  // Verify CSP isolation: owo ui room (scripts/build-ui-bundle.py & ui/room/) must NEVER allow wasm-unsafe-eval.
  const uiBundleBuilder = fs.readFileSync(path.join(REPO_ROOT, 'scripts/build-ui-bundle.py'), 'utf8');
  assert.equal(uiBundleBuilder.includes('wasm-unsafe-eval'), false);
  const uiRoomHtml = fs.readFileSync(path.join(REPO_ROOT, 'ui/room/index.html'), 'utf8');
  assert.equal(uiRoomHtml.includes('wasm-unsafe-eval'), false);

  // Verify /r/<id> room entry CSP in Rust isolates wasm-unsafe-eval strictly to room entry.
  const webSpaRs = fs.readFileSync(path.join(REPO_ROOT, 'crates/owo-roomd/src/web_spa.rs'), 'utf8');
  assert.ok(webSpaRs.includes('SPA_ROOM_ENTRY_CSP_HEADER'));
  assert.ok(webSpaRs.includes("'wasm-unsafe-eval'"));
  const listenerRs = fs.readFileSync(
    path.join(REPO_ROOT, 'crates/owo-room-server/src/listener.rs'),
    'utf8',
  );
  assert.ok(listenerRs.includes('GUEST_ROOM_ENTRY_CSP_HEADER'));
  assert.ok(listenerRs.includes("'wasm-unsafe-eval'"));
});
