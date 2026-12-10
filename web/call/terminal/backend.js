// In-browser terminal renderer backend for OwO Room Phase 3 co-working.
// Prefers locally bundled `ghostty-web` WASM (`/assets/terminal/ghostty-web.wasm`)
// and falls back automatically to locally bundled `@xterm/xterm`-compatible pure DOM.
// Strictly zero external CDNs, zero inline styles, and zero HTML string sinks.

const DEFAULT_WASM_URL = '/assets/terminal/ghostty-web.wasm';
const DEFAULT_COLS = 80;
const DEFAULT_ROWS = 24;
const MAX_SCROLLBACK_LINES = 2000;
const WASM_IN_OFFSET = 1024;
const WASM_CHUNK_BYTES = 16384;
const WASM_OUT_OFFSET = WASM_IN_OFFSET + WASM_CHUNK_BYTES;

function toBytes(input) {
  if (input instanceof Uint8Array) {
    return input;
  }
  if (typeof input === 'string') {
    return new TextEncoder().encode(input);
  }
  return new Uint8Array(0);
}

// Pure-JS ANSI/VT escape stripper matching the WASM state machine for the xterm fallback.
function stripAnsiJs(text, parserState) {
  let out = '';
  let st = parserState.state;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (st === 0) {
      if (code === 0x1b) {
        st = 1;
      } else if (code >= 0x20 || code === 0x0a || code === 0x0d || code === 0x09 || code === 0x08) {
        out += text[i];
      }
    } else if (st === 1) {
      if (code === 0x5b) st = 2; // '[' CSI
      else if (code === 0x5d) st = 3; // ']' OSC
      else st = 0;
    } else if (st === 2) {
      if (code >= 0x40 && code <= 0x7e) st = 0;
    } else if (st === 3) {
      if (code === 0x07) st = 0;
      else if (code === 0x1b) st = 4;
    } else {
      st = 0;
    }
  }
  parserState.state = st;
  return out;
}

function keyEventToTerminalSequence(event) {
  if (!event || typeof event.key !== 'string') {
    return null;
  }
  if (event.metaKey) {
    return null;
  }
  if (event.ctrlKey && event.key.length === 1) {
    const upper = event.key.toUpperCase().charCodeAt(0);
    if (upper >= 64 && upper <= 95) {
      return String.fromCharCode(upper - 64);
    }
    return null;
  }
  switch (event.key) {
    case 'Enter':
      return '\r';
    case 'Backspace':
      return '\x7f';
    case 'Tab':
      return '\t';
    case 'Escape':
      return '\x1b';
    case 'ArrowUp':
      return '\x1b[A';
    case 'ArrowDown':
      return '\x1b[B';
    case 'ArrowRight':
      return '\x1b[C';
    case 'ArrowLeft':
      return '\x1b[D';
    default:
      return event.key.length === 1 ? event.key : null;
  }
}

class TerminalSurface {
  constructor(documentObj) {
    this.documentObj = documentObj;
    this.cols = DEFAULT_COLS;
    this.rows = DEFAULT_ROWS;
    this.lines = [''];
    this.rootEl = null;
    this.preEl = null;
    this.readOnly = true;
    this.dataListeners = new Set();
    this._onKeyDown = (event) => {
      if (this.readOnly) {
        return;
      }
      const seq = keyEventToTerminalSequence(event);
      if (seq !== null) {
        if (typeof event.preventDefault === 'function') {
          event.preventDefault();
        }
        this.emitUserInput(seq);
      }
    };
    this._onPaste = (event) => {
      if (this.readOnly) {
        if (typeof event.preventDefault === 'function') {
          event.preventDefault();
        }
        return;
      }
      const text = event && event.clipboardData ? event.clipboardData.getData('text') : '';
      if (text) {
        if (typeof event.preventDefault === 'function') {
          event.preventDefault();
        }
        this.emitUserInput(text);
      }
    };
  }

  mount(containerEl, rendererName) {
    const doc = this.documentObj;
    const root = doc.createElement('div');
    root.className = 'pty-surface';
    root.dataset.ptyRenderer = rendererName;
    root.dataset.ptyReadonly = this.readOnly ? 'true' : 'false';
    root.tabIndex = 0;
    root.setAttribute('role', 'region');
    root.setAttribute('aria-label', 'Shared terminal output');

    const pre = doc.createElement('pre');
    pre.className = 'pty-buffer';
    pre.setAttribute('data-testid', 'pty-buffer');
    root.appendChild(pre);

    root.addEventListener('keydown', this._onKeyDown);
    root.addEventListener('paste', this._onPaste);

    containerEl.replaceChildren(root);
    this.rootEl = root;
    this.preEl = pre;
    this._render();
  }

  setReadOnly(readOnly) {
    this.readOnly = Boolean(readOnly);
    if (this.rootEl) {
      this.rootEl.dataset.ptyReadonly = this.readOnly ? 'true' : 'false';
    }
  }

  onData(handler) {
    if (typeof handler === 'function') {
      this.dataListeners.add(handler);
    }
    return () => this.dataListeners.delete(handler);
  }

  emitUserInput(text) {
    if (this.readOnly || !text) {
      return false;
    }
    for (const handler of this.dataListeners) {
      handler(text);
    }
    return true;
  }

  resize(cols, rows) {
    const safeCols = Math.max(1, Number(cols) || DEFAULT_COLS);
    const safeRows = Math.max(1, Number(rows) || DEFAULT_ROWS);
    this.cols = safeCols;
    this.rows = safeRows;
    if (this.rootEl) {
      this.rootEl.dataset.cols = String(safeCols);
      this.rootEl.dataset.rows = String(safeRows);
    }
  }

  appendSanitizedText(text) {
    if (!text) return;
    for (let i = 0; i < text.length; i += 1) {
      const ch = text[i];
      if (ch === '\r') {
        if (text[i + 1] === '\n') {
          this.lines.push('');
          i += 1;
        } else {
          this.lines[this.lines.length - 1] = '';
        }
      } else if (ch === '\n') {
        this.lines.push('');
      } else if (ch === '\x08') {
        const cur = this.lines[this.lines.length - 1];
        this.lines[this.lines.length - 1] = cur.slice(0, -1);
      } else {
        this.lines[this.lines.length - 1] += ch;
      }
    }
    if (this.lines.length > MAX_SCROLLBACK_LINES) {
      this.lines = this.lines.slice(this.lines.length - MAX_SCROLLBACK_LINES);
    }
    this._render();
  }

  clear() {
    this.lines = [''];
    this._render();
  }

  getScreenText() {
    return this.lines.join('\n');
  }

  getDimensions() {
    return { cols: this.cols, rows: this.rows };
  }

  dispose() {
    if (this.rootEl) {
      this.rootEl.removeEventListener('keydown', this._onKeyDown);
      this.rootEl.removeEventListener('paste', this._onPaste);
      this.rootEl.remove();
      this.rootEl = null;
      this.preEl = null;
    }
    this.dataListeners.clear();
  }

  _render() {
    if (this.preEl) {
      this.preEl.textContent = this.lines.join('\n');
    }
  }
}

export class GhosttyWasmRenderer {
  constructor({ documentObj, wasmUrl = DEFAULT_WASM_URL, loadWasm = null, fetchImpl = null } = {}) {
    this.name = 'ghostty-web';
    this.wasmUrl = wasmUrl;
    this.loadWasm = loadWasm;
    this.fetchImpl = fetchImpl;
    this.surface = new TerminalSurface(documentObj);
    this.exports = null;
    this.decoder = new TextDecoder('utf-8', { fatal: false });
  }

  async init(containerEl) {
    if (typeof WebAssembly === 'undefined' || typeof WebAssembly.instantiate !== 'function') {
      throw new Error('WebAssembly is not supported in this browser');
    }
    let bytes;
    if (typeof this.loadWasm === 'function') {
      bytes = await this.loadWasm(this.wasmUrl);
    } else {
      const fetchFn = this.fetchImpl || (typeof fetch === 'function' ? fetch : null);
      if (!fetchFn) {
        throw new Error('fetch is unavailable for loading local ghostty-web WASM');
      }
      const resp = await fetchFn(this.wasmUrl, { credentials: 'same-origin' });
      if (!resp || !resp.ok) {
        throw new Error(`failed to fetch local ghostty-web WASM (${resp ? resp.status : 'no response'})`);
      }
      bytes = new Uint8Array(await resp.arrayBuffer());
    }

    const instantiated = await WebAssembly.instantiate(bytes);
    const exportsObj = instantiated && instantiated.instance ? instantiated.instance.exports : null;
    if (
      !exportsObj ||
      !exportsObj.memory ||
      typeof exportsObj.reset !== 'function' ||
      typeof exportsObj.sanitize !== 'function'
    ) {
      throw new Error('invalid ghostty-web WASM module exports');
    }
    this.exports = exportsObj;
    this.exports.reset(DEFAULT_COLS, DEFAULT_ROWS);
    this.surface.mount(containerEl, this.name);
  }

  write(data) {
    const raw = toBytes(data);
    if (!this.exports || raw.length === 0) return;
    const mem = new Uint8Array(this.exports.memory.buffer);
    let offset = 0;
    while (offset < raw.length) {
      const end = Math.min(offset + WASM_CHUNK_BYTES, raw.length);
      const slice = raw.subarray(offset, end);
      mem.set(slice, WASM_IN_OFFSET);
      const written = this.exports.sanitize(WASM_IN_OFFSET, slice.length, WASM_OUT_OFFSET);
      if (written > 0) {
        const cleanBytes = mem.slice(WASM_OUT_OFFSET, WASM_OUT_OFFSET + written);
        this.surface.appendSanitizedText(this.decoder.decode(cleanBytes, { stream: true }));
      }
      offset = end;
    }
  }

  resize(cols, rows) {
    this.surface.resize(cols, rows);
    if (this.exports) {
      const dims = this.surface.getDimensions();
      this.exports.reset(dims.cols, dims.rows);
    }
  }

  setReadOnly(readOnly) {
    this.surface.setReadOnly(readOnly);
  }

  onData(handler) {
    return this.surface.onData(handler);
  }

  emitUserInput(text) {
    return this.surface.emitUserInput(text);
  }

  clear() {
    this.surface.clear();
  }

  getDimensions() {
    return this.surface.getDimensions();
  }

  getScreenText() {
    return this.surface.getScreenText();
  }

  dispose() {
    this.surface.dispose();
    this.exports = null;
  }
}

export class XtermFallbackRenderer {
  constructor({ documentObj } = {}) {
    this.name = 'xterm';
    this.surface = new TerminalSurface(documentObj);
    this.parserState = { state: 0 };
    this.decoder = new TextDecoder('utf-8', { fatal: false });
  }

  async init(containerEl) {
    this.surface.mount(containerEl, this.name);
  }

  write(data) {
    const text =
      typeof data === 'string'
        ? data
        : this.decoder.decode(toBytes(data), { stream: true });
    const clean = stripAnsiJs(text, this.parserState);
    this.surface.appendSanitizedText(clean);
  }

  resize(cols, rows) {
    this.surface.resize(cols, rows);
  }

  setReadOnly(readOnly) {
    this.surface.setReadOnly(readOnly);
  }

  onData(handler) {
    return this.surface.onData(handler);
  }

  emitUserInput(text) {
    return this.surface.emitUserInput(text);
  }

  clear() {
    this.parserState.state = 0;
    this.surface.clear();
  }

  getDimensions() {
    return this.surface.getDimensions();
  }

  getScreenText() {
    return this.surface.getScreenText();
  }

  dispose() {
    this.surface.dispose();
  }
}

export class TerminalBackend {
  constructor({
    documentObj = typeof document !== 'undefined' ? document : null,
    wasmUrl = DEFAULT_WASM_URL,
    loadWasm = null,
    fetchImpl = null,
  } = {}) {
    this.documentObj = documentObj;
    this.wasmUrl = wasmUrl;
    this.loadWasm = loadWasm;
    this.fetchImpl = fetchImpl;
    this.impl = null;
    this.rendererName = null;
  }

  async init(containerEl) {
    const wasmRenderer = new GhosttyWasmRenderer({
      documentObj: this.documentObj,
      wasmUrl: this.wasmUrl,
      loadWasm: this.loadWasm,
      fetchImpl: this.fetchImpl,
    });
    try {
      await wasmRenderer.init(containerEl);
      this.impl = wasmRenderer;
      this.rendererName = wasmRenderer.name;
      return this.rendererName;
    } catch (_err) {
      wasmRenderer.dispose();
      const fallback = new XtermFallbackRenderer({
        documentObj: this.documentObj,
      });
      await fallback.init(containerEl);
      this.impl = fallback;
      this.rendererName = fallback.name;
      return this.rendererName;
    }
  }

  write(data) {
    if (this.impl) {
      this.impl.write(data);
    }
  }

  resize(cols, rows) {
    if (this.impl) {
      this.impl.resize(cols, rows);
    }
  }

  setReadOnly(readOnly) {
    if (this.impl) {
      this.impl.setReadOnly(readOnly);
    }
  }

  onData(handler) {
    return this.impl ? this.impl.onData(handler) : () => {};
  }

  emitUserInput(text) {
    return this.impl ? this.impl.emitUserInput(text) : false;
  }

  clear() {
    if (this.impl) {
      this.impl.clear();
    }
  }

  getDimensions() {
    return this.impl ? this.impl.getDimensions() : { cols: DEFAULT_COLS, rows: DEFAULT_ROWS };
  }

  getScreenText() {
    return this.impl ? this.impl.getScreenText() : '';
  }

  dispose() {
    if (this.impl) {
      this.impl.dispose();
      this.impl = null;
    }
    this.rendererName = null;
  }
}
