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
  const PRODUCT_SLUGS = Object.freeze(
    new Set([
      'owo-line',
      'owo-mux',
      'owo-control',
      'owo-speak',
      'owo-terminal',
      'owo-pad',
      'owo-studio',
      'owo-macros',
      'owo-maker',
      'owo-print',
      'owo-engine',
      'owo-pixel',
      'owo-room',
      'owo-harness',
      'owo-monitor',
    ])
  );
  const CANONICAL_STATES = Object.freeze(
    new Set(['idle', 'thinking', 'working', 'happy', 'alert', 'sleeping'])
  );
  const MAX_TOASTS = 4;

  let runtimeToken = null;
  let approvalIdSeq = 0;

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

  function getTheme() {
    if (typeof document !== 'undefined' && document.documentElement && document.documentElement.dataset) {
      return normalizeTheme(document.documentElement.dataset.owoTheme);
    }
    return 'owo_brass';
  }

  function isEmbedded() {
    if (typeof document === 'undefined' || !document.documentElement) {
      return false;
    }
    const el = document.documentElement;
    if (el.dataset && el.dataset.owoEmbedded === 'true') {
      return true;
    }
    return typeof el.getAttribute === 'function' && el.getAttribute('data-owo-embedded') === 'true';
  }

  function syncEmbeddedMode(force) {
    let embedded = false;
    if (typeof force === 'boolean') {
      embedded = force;
    } else if (isEmbedded()) {
      embedded = true;
    } else if (transport() === 'owo-ui') {
      embedded = true;
    } else if (typeof location !== 'undefined' && typeof location.search === 'string' && location.search.length > 1) {
      try {
        const params = new URLSearchParams(location.search);
        const flag = params.get('embedded');
        embedded = flag === '1' || flag === 'true';
      } catch (_err) {
        embedded = false;
      }
    }

    if (typeof document !== 'undefined' && document.documentElement) {
      const el = document.documentElement;
      if (embedded) {
        if (typeof el.setAttribute === 'function') {
          el.setAttribute('data-owo-embedded', 'true');
        } else if (el.dataset) {
          el.dataset.owoEmbedded = 'true';
        }
      } else {
        if (typeof el.removeAttribute === 'function') {
          el.removeAttribute('data-owo-embedded');
        } else if (el.dataset) {
          delete el.dataset.owoEmbedded;
        }
      }
      if (typeof CustomEvent === 'function' && typeof el.dispatchEvent === 'function') {
        el.dispatchEvent(new CustomEvent('owo:embedded-change', { detail: { embedded } }));
      }
    }
    return embedded;
  }

  function validateIconBase(rawBase) {
    const base = rawBase === undefined ? './assets/product-icons/svg' : rawBase;
    if (typeof base !== 'string') {
      throw new Error('OwOUI.mountProductBadge: iconBase must be a relative or same-origin path');
    }
    const raw = base.trim();
    if (raw === '/') {
      return '';
    }
    const trimmed = raw.replace(/\/+$/, '');
    if (
      trimmed.length === 0 ||
      trimmed.startsWith('//') ||
      /^[a-z][a-z0-9+.-]*:/i.test(trimmed) ||
      trimmed.includes('..') ||
      /[\\?#\r\n\0]/.test(trimmed)
    ) {
      throw new Error('OwOUI.mountProductBadge: invalid iconBase (external URL, scheme, or traversal disallowed)');
    }
    return trimmed;
  }

  function mountProductBadge(config) {
    if (typeof document === 'undefined' || !document.body) {
      return null;
    }
    const cfg = config && typeof config === 'object' ? config : {};
    if (typeof cfg.slug !== 'string' || !PRODUCT_SLUGS.has(cfg.slug)) {
      throw new Error(`OwOUI.mountProductBadge: invalid product slug ${JSON.stringify(cfg.slug)}`);
    }
    if (typeof cfg.name !== 'string' || cfg.name.trim().length === 0 || cfg.name.trim().toLowerCase() === 'owo') {
      throw new Error('OwOUI.mountProductBadge: product name must not be empty or bare "OwO"');
    }
    const safeBase = validateIconBase(cfg.iconBase);
    const target =
      cfg.container instanceof Element
        ? cfg.container
        : document.querySelector('.owo-topbar-actions');
    if (!target) {
      throw new Error('OwOUI.mountProductBadge: no target container found (expected .owo-topbar-actions)');
    }

    const badge = document.createElement('div');
    badge.className = 'owo-product-badge';

    const icon = document.createElement('img');
    icon.className = 'owo-product-badge-icon';
    icon.setAttribute('src', `${safeBase}/${cfg.slug}.svg`);
    icon.setAttribute('alt', '');
    icon.setAttribute('decoding', 'async');
    icon.setAttribute('width', '24');
    icon.setAttribute('height', '24');
    badge.appendChild(icon);

    const title = document.createElement('span');
    title.className = 'owo-product-badge-title';
    title.textContent = cfg.name.trim();
    badge.appendChild(title);

    if (typeof cfg.meta === 'string' && cfg.meta.trim().length > 0) {
      const meta = document.createElement('span');
      meta.className = 'owo-product-badge-meta';
      meta.textContent = cfg.meta.trim();
      badge.appendChild(meta);
    }

    const dot = document.createElement('span');
    dot.className = 'owo-product-badge-dot';
    dot.setAttribute('aria-hidden', 'true');
    badge.appendChild(dot);

    function setState(nextState) {
      if (typeof nextState === 'string' && CANONICAL_STATES.has(nextState)) {
        badge.setAttribute('data-owo-state', nextState);
      } else {
        badge.removeAttribute('data-owo-state');
      }
    }

    setState(cfg.state);
    target.appendChild(badge);
    return { element: badge, setState };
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
    if (endpoint.includes('..') || /[\\\r\n\0]/.test(endpoint)) {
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
    const ttl = Number.isFinite(durationMs) && durationMs > 0 ? durationMs : 3200;

    const item = document.createElement('div');
    item.className = `owo-toast owo-toast--${safeKind}`;
    item.setAttribute('role', safeKind === 'error' ? 'alert' : 'status');
    item.textContent = String(message);

    const region = ensureToastRegion();
    while (region.children.length >= MAX_TOASTS && region.firstElementChild) {
      region.firstElementChild.remove();
    }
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
    const isModal = Boolean(cfg.modal);
    const previousFocus = document.activeElement;

    return new Promise((resolve) => {
      let settled = false;
      const card = document.createElement('section');
      card.className = cfg.danger ? 'owo-approval owo-approval--danger' : 'owo-approval';
      card.setAttribute('role', 'dialog');
      card.setAttribute('aria-modal', isModal ? 'true' : 'false');

      const header = document.createElement('div');
      header.className = 'owo-approval-header';

      const heading = document.createElement('h3');
      const headingId = `owo-approval-title-${++approvalIdSeq}`;
      heading.setAttribute('id', headingId);
      heading.textContent =
        typeof cfg.title === 'string' && cfg.title.trim().length > 0
          ? cfg.title
          : 'Confirm trust-boundary action';
      card.setAttribute('aria-labelledby', headingId);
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
      denyBtn.textContent =
        typeof cfg.denyLabel === 'string' && cfg.denyLabel.trim().length > 0
          ? cfg.denyLabel
          : 'Deny';

      const approveBtn = document.createElement('button');
      approveBtn.type = 'button';
      approveBtn.className = cfg.danger ? 'owo-btn owo-btn-danger' : 'owo-btn owo-btn-primary';
      approveBtn.textContent =
        typeof cfg.approveLabel === 'string' && cfg.approveLabel.trim().length > 0
          ? cfg.approveLabel
          : 'Approve';

      let mountNode = card;
      if (isModal) {
        const backdrop = document.createElement('div');
        backdrop.className = 'owo-modal-backdrop';
        backdrop.appendChild(card);
        mountNode = backdrop;
      }

      function finish(approved) {
        if (settled) {
          return;
        }
        settled = true;
        document.removeEventListener('keydown', onKeyDown);
        mountNode.remove();
        if (previousFocus && typeof previousFocus.focus === 'function') {
          previousFocus.focus();
        }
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
      container.appendChild(mountNode);
      denyBtn.focus();
    });
  }

  const api = Object.freeze({
    PRESETS,
    normalizeTheme,
    applyTheme,
    getTheme,
    isEmbedded,
    syncEmbeddedMode,
    mountProductBadge,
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
