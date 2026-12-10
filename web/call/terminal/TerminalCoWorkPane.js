// Side-by-side in-browser terminal co-working pane (`TerminalCoWorkPane`).
// Strictly uses document.createElement + textContent (zero HTML string sinks or inline styles).

import { TerminalBackend } from './backend.js';
import { usePtySocket } from './usePtySocket.js';

export function formatTtlCountdown(remainingMs) {
  const clampedMs = Math.max(0, Number(remainingMs) || 0);
  const totalSeconds = Math.ceil(clampedMs / 1000);
  const mins = Math.floor(totalSeconds / 60);
  const secs = totalSeconds % 60;
  return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
}

function closedBannerMessage(status, closeCode, closeReason) {
  if (status === 'policy_closed' || closeCode === 1008) {
    return 'Terminal session closed by policy (1008). Watch mode is read-only.';
  }
  if (status === 'expired') {
    return 'Terminal grant expired. Your audio and video call remains active.';
  }
  if (status === 'revoked') {
    const reason = String(closeReason || '').toLowerCase();
    if (reason.includes('kill')) {
      return 'Terminal access revoked by host Kill-Switch. Your call remains active.';
    }
    return 'Terminal access revoked by host. Your call remains active.';
  }
  return 'Terminal session closed.';
}

export class TerminalCoWorkPane {
  constructor({
    mountEl,
    sessionId,
    initialMode = 'watch',
    initialExpiresAtUnixMs = 0,
    documentObj = typeof document !== 'undefined' ? document : null,
    locationObj = typeof window !== 'undefined' ? window.location : null,
    WebSocketImpl = typeof WebSocket !== 'undefined' ? WebSocket : null,
    loadWasm = null,
    fetchImpl = null,
    nowFn = () => Date.now(),
    setIntervalFn = (cb, ms) => setInterval(cb, ms),
    clearIntervalFn = (id) => clearInterval(id),
    onClosed = null,
  } = {}) {
    this.mountEl = mountEl;
    this.sessionId = sessionId;
    this.initialMode = initialMode === 'drive' ? 'drive' : 'watch';
    this.initialExpiresAtUnixMs = Number(initialExpiresAtUnixMs) || 0;
    this.documentObj = documentObj;
    this.locationObj = locationObj;
    this.WebSocketImpl = WebSocketImpl;
    this.loadWasm = loadWasm;
    this.fetchImpl = fetchImpl;
    this.nowFn = nowFn;
    this.setIntervalFn = setIntervalFn;
    this.clearIntervalFn = clearIntervalFn;
    this.onClosed = onClosed;

    this.backend = null;
    this.socket = null;
    this.ttlTimer = null;
    this.els = {};
    this.destroyed = false;
  }

  async open() {
    this.destroyed = false;
    const doc = this.documentObj;

    const pane = doc.createElement('section');
    pane.className = 'terminal-cowork-pane';
    pane.setAttribute('data-testid', 'terminal-cowork-pane');
    pane.setAttribute('aria-label', 'Shared Terminal Co-Working Pane');

    const header = doc.createElement('header');
    header.className = 'pty-header';

    const titleGroup = doc.createElement('div');
    titleGroup.className = 'pty-header-group';

    const modePill = doc.createElement('span');
    modePill.className = 'pty-mode-pill pty-mode-pill--watch';
    modePill.setAttribute('data-testid', 'pty-mode-pill');
    modePill.dataset.ptyMode = this.initialMode;
    titleGroup.appendChild(modePill);

    const rendererBadge = doc.createElement('span');
    rendererBadge.className = 'pty-meta-badge';
    rendererBadge.setAttribute('data-testid', 'pty-renderer');
    rendererBadge.textContent = 'initializing';
    titleGroup.appendChild(rendererBadge);

    const metaGroup = doc.createElement('div');
    metaGroup.className = 'pty-header-group';

    const dimsEl = doc.createElement('span');
    dimsEl.className = 'pty-meta-badge';
    dimsEl.setAttribute('data-testid', 'pty-dims');
    dimsEl.textContent = '80 × 24';
    metaGroup.appendChild(dimsEl);

    const ttlEl = doc.createElement('span');
    ttlEl.className = 'pty-meta-badge pty-ttl-badge';
    ttlEl.setAttribute('data-testid', 'pty-ttl');
    ttlEl.textContent = formatTtlCountdown(this.initialExpiresAtUnixMs - this.nowFn());
    metaGroup.appendChild(ttlEl);

    header.appendChild(titleGroup);
    header.appendChild(metaGroup);

    const statusBanner = doc.createElement('div');
    statusBanner.className = 'pty-status-banner is-hidden';
    statusBanner.setAttribute('data-testid', 'pty-status-banner');
    statusBanner.setAttribute('role', 'status');

    const body = doc.createElement('div');
    body.className = 'pty-body';
    body.setAttribute('data-testid', 'pty-body');

    pane.appendChild(header);
    pane.appendChild(statusBanner);
    pane.appendChild(body);
    this.mountEl.replaceChildren(pane);

    this.els = { pane, modePill, rendererBadge, dimsEl, ttlEl, statusBanner, body };
    this._syncModePill(this.initialMode);

    this.backend = new TerminalBackend({
      documentObj: doc,
      loadWasm: this.loadWasm,
      fetchImpl: this.fetchImpl,
    });
    const rendererName = await this.backend.init(body);
    this.backend.setReadOnly(this.initialMode !== 'drive');
    rendererBadge.textContent = rendererName;
    rendererBadge.dataset.ptyRenderer = rendererName;

    this.socket = usePtySocket({
      sessionId: this.sessionId,
      initialMode: this.initialMode,
      initialExpiresAtUnixMs: this.initialExpiresAtUnixMs,
      locationObj: this.locationObj,
      WebSocketImpl: this.WebSocketImpl,
      onOutput: (bytes) => {
        if (this.backend) {
          this.backend.write(bytes);
        }
      },
      onResize: ({ cols, rows }) => {
        if (this.backend) {
          this.backend.resize(cols, rows);
        }
        this._syncDimensions(cols, rows);
      },
      onGrantUpdated: ({ mode, expiresAtUnixMs }) => {
        this._syncModePill(mode);
        if (this.backend) {
          this.backend.setReadOnly(mode !== 'drive');
        }
        this._syncTtl(expiresAtUnixMs);
      },
      onStateChange: (snap) => {
        this._syncModePill(snap.mode);
        this._syncDimensions(snap.cols, snap.rows);
        this._syncTtl(snap.expiresAtUnixMs);
        if (this.backend) {
          this.backend.setReadOnly(snap.mode !== 'drive' || snap.status !== 'connected');
        }
        if (
          snap.status === 'revoked' ||
          snap.status === 'expired' ||
          snap.status === 'policy_closed' ||
          snap.status === 'closed'
        ) {
          this._handleClosed(snap);
        }
      },
    });

    this.backend.onData((text) => {
      if (this.socket) {
        this.socket.sendInput(text);
      }
    });

    this._startTtlTimer();
    this.socket.connect();
  }

  getBackend() {
    return this.backend;
  }

  getSocket() {
    return this.socket;
  }

  destroy() {
    this.destroyed = true;
    this._stopTtlTimer();
    if (this.socket) {
      this.socket.close();
      this.socket = null;
    }
    if (this.backend) {
      this.backend.dispose();
      this.backend = null;
    }
    if (this.mountEl) {
      this.mountEl.replaceChildren();
    }
  }

  _syncModePill(mode) {
    const isDrive = mode === 'drive';
    this.els.modePill.dataset.ptyMode = isDrive ? 'drive' : 'watch';
    this.els.modePill.textContent = isDrive ? 'DRIVE (Interactive)' : 'WATCH (Read-Only)';
    this.els.modePill.classList.toggle('pty-mode-pill--drive', isDrive);
    this.els.modePill.classList.toggle('pty-mode-pill--watch', !isDrive);
  }

  _syncDimensions(cols, rows) {
    this.els.dimsEl.textContent = `${cols} × ${rows}`;
  }

  _syncTtl(expiresAtUnixMs) {
    const remaining = (Number(expiresAtUnixMs) || 0) - this.nowFn();
    this.els.ttlEl.textContent = formatTtlCountdown(remaining);
  }

  _startTtlTimer() {
    this._stopTtlTimer();
    this.ttlTimer = this.setIntervalFn(() => {
      if (!this.socket || this.destroyed) return;
      const snap = this.socket.getState();
      this._syncTtl(snap.expiresAtUnixMs);
    }, 1000);
  }

  _stopTtlTimer() {
    if (this.ttlTimer !== null) {
      this.clearIntervalFn(this.ttlTimer);
      this.ttlTimer = null;
    }
  }

  _handleClosed(snap) {
    this._stopTtlTimer();
    if (this.els.statusBanner) {
      this.els.statusBanner.textContent = closedBannerMessage(
        snap.status,
        snap.closeCode,
        snap.closeReason,
      );
      this.els.statusBanner.dataset.ptyStatus = snap.status;
      this.els.statusBanner.classList.remove('is-hidden');
    }
    if (typeof this.onClosed === 'function') {
      this.onClosed(snap);
    }
  }
}
