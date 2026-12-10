/* The OwO Line - Shared Zero-Network Local WebView Runtime Helper (v1.0.0)
 * Strict-CSP compliant: zero eval, zero innerHTML, zero external network calls.
 * Works identically over owo-ui:// (OwO Mux webview session -> 0600 AF_UNIX) or
 * ephemeral 127.0.0.1 loopback + 32-hex X-OwO-Token header in a browser; both
 * served only by owo-control (owo ui), never a product-private transport. */

(function initOwOUI(root) {
  'use strict';

  const PRESETS = Object.freeze([
    'owo_brass',
    'midnight',
    'nord',
    'gruvbox',
    'catppuccin',
    'tokyo_night',
    'monochrome_dark',
    'slate_light',
    'monochrome_light',
  ]);

  const PRESET_ALIASES = Object.freeze({
    'owo-brass': 'owo_brass',
    owobrass: 'owo_brass',
    default: 'owo_brass',
    'gruvbox-dark': 'gruvbox',
    gruvbox_dark: 'gruvbox',
    'catppuccin-mocha': 'catppuccin',
    catppuccin_mocha: 'catppuccin',
    'tokyo-night': 'tokyo_night',
    'monochrome-dark': 'monochrome_dark',
    'mono-dark': 'monochrome_dark',
    mono_dark: 'monochrome_dark',
    'slate-light': 'slate_light',
    light: 'slate_light',
    'monochrome-light': 'monochrome_light',
    'mono-light': 'monochrome_light',
    mono_light: 'monochrome_light',
  });

  const LIGHT_PRESETS = Object.freeze(new Set(['slate_light', 'monochrome_light']));
  const TOKEN_RE = /^[0-9a-f]{32,128}$/i;

  let runtimeToken = null;

  function normalizeTheme(raw) {
    if (typeof raw !== 'string') {
      return 'owo_brass';
    }
    const key = raw.trim().toLowerCase().replace(/\s+/g, '_');
    if (PRESETS.includes(key)) {
      return key;
    }
    const dashed = key.replace(/_/g, '-');
    if (Object.prototype.hasOwnProperty.call(PRESET_ALIASES, key)) {
      return PRESET_ALIASES[key];
    }
    if (Object.prototype.hasOwnProperty.call(PRESET_ALIASES, dashed)) {
      return PRESET_ALIASES[dashed];
    }
    return 'owo_brass';
  }

  function applyTheme(preset) {
    const id = normalizeTheme(preset);
    if (typeof document !== 'undefined' && document.documentElement) {
      document.documentElement.dataset.owoTheme = id;
      const scheme = LIGHT_PRESETS.has(id) ? 'light' : 'dark';
      const meta = document.querySelector('meta[name="color-scheme"]');
      if (meta) {
        meta.setAttribute('content', scheme);
      }
      if (typeof CustomEvent === 'function') {
        document.documentElement.dispatchEvent(
          new CustomEvent('owo:theme-change', { detail: { preset: id, appearance: scheme } })
        );
      }
    }
    return id;
  }

  function transport() {
    if (typeof location === 'undefined') {
      return 'offline';
    }
    if (location.protocol === 'owo-ui:') {
      return 'owo-ui';
    }
    if (
      (location.protocol === 'http:' || location.protocol === 'https:') &&
      (location.hostname === '127.0.0.1' ||
        location.hostname === '::1' ||
        location.hostname === '[::1]')
    ) {
      return 'loopback';
    }
    return 'offline';
  }

  function setToken(token) {
    if (typeof token !== 'string' || !TOKEN_RE.test(token.trim())) {
      throw new Error('OwOUI.setToken: expected a 32+ character hex session token');
    }
    runtimeToken = token.trim();
  }

  function getToken() {
    if (runtimeToken) {
      return runtimeToken;
    }
    if (typeof document !== 'undefined') {
      const meta = document.querySelector('meta[name="owo-token"]');
      const value = meta ? meta.getAttribute('content') : null;
      if (typeof value === 'string' && TOKEN_RE.test(value.trim())) {
        return value.trim();
      }
    }
    return null;
  }

  function validateEndpoint(endpoint) {
    if (typeof endpoint !== 'string' || !endpoint.startsWith('/') || endpoint.startsWith('//')) {
      throw new Error('OwOUI.call: endpoint must be a same-origin path starting with "/"');
    }
    if (endpoint.includes('..') || /[\r\n\0]/.test(endpoint)) {
      throw new Error('OwOUI.call: endpoint contains disallowed traversal or control characters');
    }
    return endpoint;
  }

  async function call(endpoint, body, options) {
    const safePath = validateEndpoint(endpoint);
    const mode = transport();
    if (mode === 'offline') {
      throw new Error(
        'OwOUI.call refused: unsupported origin (expected owo-ui:// or 127.0.0.1 loopback)'
      );
    }

    const opts = options && typeof options === 'object' ? options : {};
    const method = typeof opts.method === 'string' ? opts.method.toUpperCase() : body === undefined ? 'GET' : 'POST';
    const headers = {
      Accept: 'application/json',
    };

    if (mode === 'loopback') {
      const token = getToken();
      if (!token) {
        throw new Error('OwOUI.call refused: missing X-OwO-Token for 127.0.0.1 loopback transport');
      }
      headers['X-OwO-Token'] = token;
    }

    const fetchInit = {
      method,
      headers,
      credentials: 'same-origin',
    };

    if (body !== undefined && method !== 'GET' && method !== 'HEAD') {
      headers['Content-Type'] = 'application/json';
      fetchInit.body = JSON.stringify(body);
    }

    const response = await fetch(safePath, fetchInit);
    const text = await response.text();
    let parsed = null;
    if (text.length > 0) {
      try {
        parsed = JSON.parse(text);
      } catch (_err) {
        if (!response.ok) {
          throw new Error(`OwOUI.call ${safePath} failed (${response.status}): ${text}`);
        }
        throw new Error(`OwOUI.call ${safePath}: expected JSON response`);
      }
    }

    if (!response.ok) {
      const detail =
        parsed && typeof parsed.error === 'string'
          ? parsed.error
          : parsed && typeof parsed.message === 'string'
            ? parsed.message
            : response.statusText || 'request failed';
      const err = new Error(`OwOUI.call ${safePath} failed (${response.status}): ${detail}`);
      err.status = response.status;
      err.payload = parsed;
      throw err;
    }

    return parsed;
  }

  function ensureToastRegion() {
    let region = document.querySelector('.owo-toast-region');
    if (!region) {
      region = document.createElement('div');
      region.className = 'owo-toast-region';
      region.setAttribute('aria-live', 'polite');
      document.body.appendChild(region);
    }
    return region;
  }

  function toast(message, kind, durationMs) {
    if (typeof document === 'undefined' || !document.body) {
      return null;
    }
    const safeKind = kind === 'warn' || kind === 'error' ? kind : 'ok';
    const ttl = typeof durationMs === 'number' && durationMs > 0 ? durationMs : 3200;

    const item = document.createElement('div');
    item.className = `owo-toast owo-toast--${safeKind}`;
    item.setAttribute('role', safeKind === 'error' ? 'alert' : 'status');
    item.textContent = String(message);

    const region = ensureToastRegion();
    region.appendChild(item);

    const timer = setTimeout(() => {
      item.remove();
    }, ttl);

    return function dismiss() {
      clearTimeout(timer);
      item.remove();
    };
  }

  function confirmApproval(config) {
    if (typeof document === 'undefined' || !document.body) {
      return Promise.resolve(false);
    }
    const cfg = config && typeof config === 'object' ? config : {};
    const container = cfg.container instanceof Element ? cfg.container : document.body;

    return new Promise((resolve) => {
      let settled = false;
      const card = document.createElement('section');
      card.className = cfg.danger ? 'owo-approval owo-approval--danger' : 'owo-approval';
      card.setAttribute('role', 'dialog');
      card.setAttribute('aria-modal', 'false');

      const header = document.createElement('div');
      header.className = 'owo-approval-header';

      const heading = document.createElement('h3');
      heading.textContent = typeof cfg.title === 'string' ? cfg.title : 'Confirm trust-boundary action';
      header.appendChild(heading);

      if (typeof cfg.badge === 'string' && cfg.badge.length > 0) {
        const badge = document.createElement('span');
        badge.className = cfg.danger ? 'owo-pill owo-pill--alert' : 'owo-pill owo-pill--working';
        badge.textContent = cfg.badge;
        header.appendChild(badge);
      }
      card.appendChild(header);

      if (typeof cfg.summary === 'string' && cfg.summary.length > 0) {
        const summary = document.createElement('p');
        summary.textContent = cfg.summary;
        card.appendChild(summary);
      }

      if (typeof cfg.scope === 'string' && cfg.scope.length > 0) {
        const scope = document.createElement('div');
        scope.className = 'owo-approval-scope';
        scope.textContent = cfg.scope;
        card.appendChild(scope);
      }

      if (Array.isArray(cfg.diffLines) && cfg.diffLines.length > 0) {
        const pre = document.createElement('pre');
        pre.className = 'owo-diff';
        for (const rawLine of cfg.diffLines) {
          const lineText = String(rawLine);
          const span = document.createElement('span');
          if (lineText.startsWith('+') && !lineText.startsWith('+++')) {
            span.className = 'owo-diff-line owo-diff-add';
          } else if (lineText.startsWith('-') && !lineText.startsWith('---')) {
            span.className = 'owo-diff-line owo-diff-del';
          } else if (lineText.startsWith('@@')) {
            span.className = 'owo-diff-line owo-diff-hunk';
          } else {
            span.className = 'owo-diff-line';
          }
          span.textContent = lineText;
          pre.appendChild(span);
        }
        card.appendChild(pre);
      }

      const actions = document.createElement('div');
      actions.className = 'owo-approval-actions';

      const denyBtn = document.createElement('button');
      denyBtn.type = 'button';
      denyBtn.className = 'owo-btn';
      denyBtn.textContent = typeof cfg.denyLabel === 'string' ? cfg.denyLabel : 'Deny';

      const approveBtn = document.createElement('button');
      approveBtn.type = 'button';
      approveBtn.className = cfg.danger ? 'owo-btn owo-btn-danger' : 'owo-btn owo-btn-primary';
      approveBtn.textContent = typeof cfg.approveLabel === 'string' ? cfg.approveLabel : 'Approve';

      function finish(approved) {
        if (settled) {
          return;
        }
        settled = true;
        document.removeEventListener('keydown', onKeyDown);
        card.remove();
        resolve(approved);
      }

      function onKeyDown(event) {
        if (event.key === 'Escape') {
          finish(false);
        }
      }

      denyBtn.addEventListener('click', () => finish(false));
      approveBtn.addEventListener('click', () => finish(true));
      document.addEventListener('keydown', onKeyDown);

      actions.appendChild(denyBtn);
      actions.appendChild(approveBtn);
      card.appendChild(actions);
      container.appendChild(card);
      denyBtn.focus();
    });
  }

  const api = Object.freeze({
    PRESETS,
    normalizeTheme,
    applyTheme,
    transport,
    setToken,
    getToken,
    call,
    toast,
    confirmApproval,
  });

  if (root && typeof root === 'object') {
    root.OwOUI = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : window);
